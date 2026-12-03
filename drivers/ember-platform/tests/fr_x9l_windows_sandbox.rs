//! SPEC `FR-X9l` on Windows: commands run through the restricted-token enforcer write only where
//! their sandbox allows. The test binary is its own supervisor (`harness = false`): the enforcer
//! starts `<this binary> __sandbox-run ...`, and `main` hands that to the driver as ember-node's
//! `main` does. Every path, the node state directory included, is in the repository's
//! `.scratch/`. Elsewhere than Windows the test reports that it does not apply.

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use ember_platform::sandbox::windows::plan::simplify;
    use ember_platform::sandbox::{Access, RunContext, Sandbox, SandboxPath, Target};
    use ember_platform::types::{CommandSpec, Program};

    struct Scratch {
        _dir: tempfile::TempDir,
        root: PathBuf,
        state: PathBuf,
    }

    fn scratch() -> Scratch {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows-run");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::tempdir_in(&base).unwrap();
        let real = simplify(&std::fs::canonicalize(dir.path()).unwrap());
        let (root, state) = (real.join("root"), real.join("state"));
        std::fs::create_dir_all(root.join("proj")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        Scratch { _dir: dir, root, state }
    }

    fn entry(path: &Path, access: Access) -> SandboxPath {
        SandboxPath { target: Target::Path(path.to_path_buf()), access }
    }

    fn sandbox(paths: Vec<SandboxPath>) -> Sandbox {
        Sandbox { read_all: true, paths, network: true, deny_read_globs: vec![] }
    }

    fn command(argv: Vec<String>, cwd: &Path) -> CommandSpec {
        CommandSpec { program: Program::Argv(argv), cwd: cwd.to_path_buf(), env: Default::default(), env_clear: false }
    }

    /// Runs `cmd.exe /C <line>` under `sandbox` and answers whether it exited with 0.
    fn run(s: &Scratch, sandbox: &Sandbox, line: &str) -> bool {
        let mut command = command(vec!["cmd.exe".into(), "/C".into(), line.into()], &s.root);
        let run = RunContext { terminal: false, state_dir: Some(&s.state) };
        ember_platform::sandbox::enforcer().wrap_run(sandbox, &mut command, &run).expect("the sandbox is enforced");
        let Program::Argv(argv) = &command.program else { panic!("the enforcer answers an argv") };
        assert_eq!(argv[1], ember_platform::sandbox::SUPERVISOR_SUBCOMMAND, "{argv:?}");
        let out = Command::new(&argv[0]).args(&argv[1..]).current_dir(&s.root).output().unwrap();
        eprintln!("{line}: {:?} {} {}", out.status, String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        out.status.success()
    }

    fn icacls_grant(path: &Path, sid: &str) {
        let status = Command::new("icacls").arg(path).args(["/grant", &format!("*{sid}:(OI)(CI)F")]).status().unwrap();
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
        // Writing to NUL still works: RESTRICTED is among the restricting SIDs.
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
        assert!(!target.exists(), "a broad write grant does not reach the sandbox");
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
        assert!(!run(&s, &sb, &format!("echo x> {}", proj.join(".git").join("config").display())));
        assert!(!proj.join(".git").join("config").exists());
        // Missing read-only paths get placeholders: they cannot be created or removed, and they
        // are gone after the run.
        assert!(!run(&s, &sb, &format!("echo x> {}", proj.join(".codex").join("f").display())));
        assert!(!run(&s, &sb, &format!("echo x> {}", proj.join("notes.txt").display())));
        assert!(!run(&s, &sb, &format!("rmdir {}", proj.join(".codex").display())));
        assert!(!proj.join(".codex").exists(), "the placeholder folder was removed after the run");
        assert!(!proj.join("notes.txt").exists(), "the placeholder file was removed after the run");
        assert!(run(&s, &sb, &format!("echo x> {}", proj.join("free.txt").display())));
    }

    pub fn fr_x9l_windows_network_off_or_deny_read_before_setup_is_refused_with_the_reason() {
        let s = scratch();
        let run = RunContext { terminal: false, state_dir: Some(&s.state) };
        let mut cmd = command(vec!["cmd.exe".into()], &s.root);
        let mut off = sandbox(vec![entry(&s.root.join("proj"), Access::Write)]);
        off.network = false;
        let err = ember_platform::sandbox::enforcer().wrap_run(&off, &mut cmd, &run).unwrap_err();
        assert!(err.reason.contains("network off") && err.reason.contains("ember-node sandbox setup"), "{err}");
        let deny = sandbox(vec![entry(&s.root.join("proj"), Access::Write), entry(&s.root.join("proj").join("secret"), Access::Deny)]);
        let err = ember_platform::sandbox::enforcer().wrap_run(&deny, &mut cmd, &run).unwrap_err();
        assert!(err.reason.contains("denies reads") && err.reason.contains("ember-node sandbox setup"), "{err}");
        assert_eq!(cmd.program, Program::Argv(vec!["cmd.exe".into()]), "a refused command is left as it was");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(ember_platform::sandbox::SUPERVISOR_SUBCOMMAND) {
        std::process::exit(ember_platform::sandbox::supervisor_main(&args[2..]));
    }
    #[cfg(windows)]
    {
        let tests: [(&str, fn()); 4] = [
            ("fr_x9l_windows_denied_write_fails_and_allowed_write_succeeds", windows::fr_x9l_windows_denied_write_fails_and_allowed_write_succeeds),
            ("fr_x9l_windows_everyone_writable_folders_stay_read_only", windows::fr_x9l_windows_everyone_writable_folders_stay_read_only),
            ("fr_x9l_windows_read_only_entries_inside_a_writable_root", windows::fr_x9l_windows_read_only_entries_inside_a_writable_root),
            (
                "fr_x9l_windows_network_off_or_deny_read_before_setup_is_refused_with_the_reason",
                windows::fr_x9l_windows_network_off_or_deny_read_before_setup_is_refused_with_the_reason,
            ),
        ];
        let filter = args.iter().skip(1).find(|a| !a.starts_with('-')).cloned();
        let mut failed = 0;
        for (name, test) in tests {
            if filter.as_deref().is_some_and(|f| !name.contains(f)) {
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
