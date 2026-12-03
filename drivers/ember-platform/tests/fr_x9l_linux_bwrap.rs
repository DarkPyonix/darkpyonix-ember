//! The Linux sandbox enforcer run for real: commands under bubblewrap can write only where the
//! sandbox allows, cannot read denied files, have no network, cannot create protected paths that
//! do not exist yet, and keep their terminal under a PTY. Linux nodes require `bwrap`, so on
//! Linux a missing or unusable `bwrap` fails these tests.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Output;

use ember_platform::sandbox::{Access, Mechanism, Sandbox, SandboxEnforcer, SandboxPath, Target};
use ember_platform::sandbox::SUPERVISOR_SUBCOMMAND;
use ember_platform::sandbox_linux::{bwrap_args, run_supervised, supervisor_argv, wrap_argv, Bubblewrap, Exit, Host};
use ember_platform::types::{CommandSpec, ExecEvent, Program, PtySize};

/// A fresh directory in the repository's `.scratch/`, by its real path.
fn scratch() -> (tempfile::TempDir, PathBuf) {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/sandbox-linux");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::Builder::new().prefix("x9l-run").tempdir_in(&base).unwrap();
    let real = dir.path().canonicalize().unwrap();
    (dir, real)
}

fn entry(path: &Path, access: Access) -> SandboxPath {
    SandboxPath { target: Target::Path(path.to_path_buf()), access }
}

/// Runs `script` with `/bin/sh -c` in `cwd`, confined by `sandbox`.
fn run(enforcer: &Bubblewrap, sandbox: &Sandbox, cwd: &Path, script: &str) -> Output {
    let mut command =
        CommandSpec { program: Program::Shell(script.into()), cwd: cwd.to_path_buf(), env: Default::default(), env_clear: false };
    let mechanism = enforcer.wrap(sandbox, &mut command).unwrap_or_else(|e| panic!("bwrap is required on Linux: {e}"));
    assert_eq!(mechanism, Mechanism::LinuxBubblewrap);
    let Program::Argv(argv) = &command.program else { panic!("not wrapped: {command:?}") };
    assert!(argv[0].ends_with("bwrap"), "{argv:?}");
    std::process::Command::new(&argv[0]).args(&argv[1..]).current_dir(cwd).output().unwrap()
}

#[test]
fn fr_x9l_linux_bwrap_denies_writes_outside_the_allowed_root_and_allows_inside() {
    let (_dir, root) = scratch();
    let allowed = root.join("allowed");
    let other = root.join("other");
    std::fs::create_dir(&allowed).unwrap();
    std::fs::create_dir(&other).unwrap();
    let sandbox = Sandbox { read_all: true, paths: vec![entry(&allowed, Access::Write)], network: false, deny_read_globs: vec![] };
    let enforcer = Bubblewrap::new();

    let ok = run(&enforcer, &sandbox, &allowed, "echo yes > ok.txt");
    assert!(ok.status.success(), "allowed write failed: {}", String::from_utf8_lossy(&ok.stderr));
    assert_eq!(std::fs::read_to_string(allowed.join("ok.txt")).unwrap(), "yes\n");

    let denied = run(&enforcer, &sandbox, &allowed, &format!("echo no > {}/no.txt", other.display()));
    assert!(!denied.status.success(), "a write outside the allowed root succeeded");
    assert!(!other.join("no.txt").exists(), "the denied write reached the disk");
}

#[test]
fn fr_x9l_linux_bwrap_hides_denied_paths_and_glob_matches() {
    let (_dir, root) = scratch();
    let proj = root.join("proj");
    let secrets = proj.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::write(secrets.join("key"), "top-secret-key").unwrap();
    std::fs::write(proj.join(".env"), "TOKEN=top-secret-env").unwrap();
    std::fs::write(proj.join("a.txt"), "visible").unwrap();
    let sandbox = Sandbox {
        read_all: true,
        paths: vec![entry(&proj, Access::Write), entry(&secrets, Access::Deny)],
        network: true,
        deny_read_globs: vec!["**/.env".into()],
    };
    let enforcer = Bubblewrap::new();

    let out = run(&enforcer, &sandbox, &proj, "cat a.txt; cat secrets/key; cat .env; echo x > secrets/new");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("visible"), "{stdout}");
    assert!(!stdout.contains("top-secret"), "a denied file was read: {stdout}");
    assert!(!secrets.join("new").exists(), "a denied directory was written");
}

#[test]
fn fr_x9l_linux_bwrap_without_network_sees_only_loopback() {
    let (_dir, root) = scratch();
    let sandbox = Sandbox { read_all: true, paths: vec![], network: false, deny_read_globs: vec![] };
    let out = run(&Bubblewrap::new(), &sandbox, &root, "cat /proc/net/dev");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let interfaces: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(2)
        .filter_map(|l| l.split(':').next().map(|n| n.trim().to_string()))
        .collect();
    assert!(interfaces.iter().all(|i| i == "lo"), "network interfaces inside the sandbox: {interfaces:?}");
}

#[test]
fn fr_x9l_linux_bwrap_restricted_read_shows_only_the_named_paths() {
    let (_dir, root) = scratch();
    let proj = root.join("proj");
    let other = root.join("other");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("o.txt"), "outside").unwrap();
    let sandbox = Sandbox {
        read_all: false,
        paths: vec![SandboxPath { target: Target::Minimal, access: Access::Read }, entry(&proj, Access::Write)],
        network: false,
        deny_read_globs: vec![],
    };
    let out = run(&Bubblewrap::new(), &sandbox, &proj, &format!("echo in > in.txt; cat {}/o.txt", other.display()));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("outside"), "an unlisted path was readable");
    assert_eq!(std::fs::read_to_string(proj.join("in.txt")).unwrap(), "in\n");
}

#[test]
fn fr_x9l_linux_bwrap_keeps_missing_protected_paths_from_being_created_and_cleans_up() {
    let (_dir, root) = scratch();
    let proj = root.join("proj");
    std::fs::create_dir(&proj).unwrap();
    let registry = root.join("registry");
    std::fs::create_dir(&registry).unwrap();
    let sandbox = Sandbox {
        read_all: true,
        paths: vec![entry(&proj, Access::Write), entry(&proj.join(".codex"), Access::Read), entry(&proj.join("later/secret"), Access::Deny)],
        network: false,
        deny_read_globs: vec![],
    };
    let host = Host { registry: Some(registry.clone()), ..Host::probe() };
    let plan = bwrap_args(&sandbox, &proj, &host, false).unwrap().expect("wrapped");
    assert_eq!(plan.placeholders.len(), 2, "{:?}", plan.placeholders);
    let bwrap = Bubblewrap::new();
    let bwrap = bwrap.program().unwrap_or_else(|e| panic!("bwrap is required on Linux: {e}"));
    let script = format!(
        "cd '{}' || exit 12; if touch .codex/x 2>/dev/null; then exit 10; fi; \
         if mkdir -p later/secret 2>/dev/null; then exit 11; fi; echo ok > ok.txt",
        proj.display()
    );
    let inner = wrap_argv(bwrap.to_str().unwrap(), plan.args, vec!["/bin/sh".into(), "-c".into(), script]);
    let argv = supervisor_argv("ember-node", &registry, &plan.placeholders, inner).unwrap();
    assert_eq!(argv[1], SUPERVISOR_SUBCOMMAND);
    // The supervisor's work, run in this process instead of `ember-node __sandbox-run`.
    let exit = run_supervised(&argv[2..]);
    assert_eq!(exit, Exit::Code(0), "10: a protected folder was written, 11: a denied path was created, 12: no project");
    assert_eq!(std::fs::read_to_string(proj.join("ok.txt")).unwrap(), "ok\n");
    assert!(!proj.join(".codex").exists(), "the .codex placeholder was left behind");
    assert!(!proj.join("later").exists(), "the later placeholder was left behind");
    assert_eq!(std::fs::read_dir(&registry).unwrap().filter(|e| e.as_ref().unwrap().file_name() != ".lock").count(), 0);
}

#[tokio::test]
async fn fr_x9l_linux_pty_keeps_its_terminal() {
    let (_dir, root) = scratch();
    let sandbox = Sandbox { read_all: true, paths: vec![entry(&root, Access::Write)], network: false, deny_read_globs: vec![] };
    let mut command = CommandSpec {
        program: Program::Shell("test -t 0 && test -t 1 && exec 3</dev/tty && echo TTY-OK".into()),
        cwd: root.clone(),
        env: Default::default(),
        env_clear: false,
    };
    Bubblewrap::new().wrap_terminal(&sandbox, &mut command, true).unwrap_or_else(|e| panic!("bwrap is required on Linux: {e}"));
    let Program::Argv(argv) = &command.program else { panic!("not wrapped") };
    assert!(!argv.iter().any(|a| a == "--new-session"), "{argv:?}");
    let mut running = ember_platform::exec::spawn_pty(&command, &root, PtySize { rows: 24, cols: 80 }).unwrap();
    let mut output = Vec::new();
    let mut exit = None;
    while let Some(event) = tokio::time::timeout(std::time::Duration::from_secs(30), running.events.recv()).await.expect("timed out") {
        match event {
            ExecEvent::Stdout { data } | ExecEvent::Stderr { data } => output.extend(data),
            ExecEvent::Exit { code, .. } => exit = Some(code),
            ExecEvent::Error { message } => panic!("{message}"),
            ExecEvent::Started { .. } => {}
        }
    }
    let output = String::from_utf8_lossy(&output);
    assert_eq!(exit, Some(Some(0)), "{output}");
    assert!(output.contains("TTY-OK"), "{output}");
}
