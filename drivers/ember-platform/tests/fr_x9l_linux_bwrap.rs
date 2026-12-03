//! The Linux sandbox enforcer run for real: commands under bubblewrap can write only where the
//! sandbox allows, cannot read denied files and have no network. Linux nodes require `bwrap`, so
//! on Linux a missing or unusable `bwrap` fails these tests.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Output;

use ember_platform::sandbox::{Access, Mechanism, Sandbox, SandboxEnforcer, SandboxPath, Target};
use ember_platform::sandbox_linux::Bubblewrap;
use ember_platform::types::{CommandSpec, Program};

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
