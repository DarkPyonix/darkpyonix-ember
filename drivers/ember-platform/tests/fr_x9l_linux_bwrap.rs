//! The Linux sandbox enforcer run for real: commands under bubblewrap can write only where the
//! sandbox allows, cannot read denied files, have no network, cannot create protected paths that
//! do not exist yet, and keep their terminal under a PTY. Linux nodes require `bwrap`, so on
//! Linux a missing or unusable `bwrap` fails these tests.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Output;

use ember_platform::sandbox::{Access, Mechanism, RunContext, Sandbox, SandboxEnforcer, SandboxPath, Target, SUPERVISOR_SUBCOMMAND};
use ember_platform::sandbox_linux::{bwrap_args, reads_parent_folders, registry_in, run_supervised, supervisor_argv, wrap_argv, Bubblewrap, Exit, Host};
use ember_platform::types::{CommandSpec, ExecEvent, Program, PtySize};

/// This test program is its own supervisor, as ember-node is: started as `<this> __sandbox-run
/// ...`, it does that work before the test harness reads the arguments.
#[used]
#[link_section = ".init_array"]
static SUPERVISOR: extern "C" fn() = {
    extern "C" fn supervise() {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some(ember_platform::sandbox::SUPERVISOR_SUBCOMMAND) {
            std::process::exit(ember_platform::sandbox::supervisor_main(&args[2..]));
        }
    }
    supervise
};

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

/// The node state directory of these tests: the home override, inside the repository's
/// `.scratch/`, never `$HOME`.
fn state_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/sandbox-linux/run-state");
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// Runs `script` with `/bin/sh -c` in `cwd`, confined by `sandbox`.
fn run(enforcer: &Bubblewrap, sandbox: &Sandbox, cwd: &Path, script: &str) -> Output {
    let mut command =
        CommandSpec { program: Program::Shell(script.into()), cwd: cwd.to_path_buf(), env: Default::default(), env_clear: false };
    let state = state_dir();
    let context = RunContext { terminal: false, state_dir: Some(&state) };
    let mechanism = enforcer.wrap_run(sandbox, &mut command, &context).unwrap_or_else(|e| panic!("bwrap is required on Linux: {e}"));
    assert_eq!(mechanism, Mechanism::LinuxBubblewrap);
    let Program::Argv(argv) = &command.program else { panic!("not wrapped: {command:?}") };
    assert_eq!(argv.get(1).is_some_and(|a| a == SUPERVISOR_SUBCOMMAND), !sandbox.network, "{argv:?}");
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
    let host = Host { registry: Some(registry.clone()), ..Host::probe(None) };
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
    let argv = supervisor_argv("ember-node", true, Some(&registry), &plan.placeholders, inner).unwrap();
    assert_eq!(argv[1], SUPERVISOR_SUBCOMMAND);
    // The supervisor's work, run in this process instead of `ember-node __sandbox-run`.
    let exit = run_supervised(&argv[2..]);
    assert_eq!(exit, Exit::Code(0), "10: a protected folder was written, 11: a denied path was created, 12: no project");
    assert_eq!(std::fs::read_to_string(proj.join("ok.txt")).unwrap(), "ok\n");
    assert!(!proj.join(".codex").exists(), "the .codex placeholder was left behind");
    assert!(!proj.join("later").exists(), "the later placeholder was left behind");
    let left: Vec<_> = std::fs::read_dir(&registry).unwrap().map(|e| e.unwrap().file_name()).filter(|n| n != ".lock" && n != "denied").collect();
    assert!(left.is_empty(), "records left in the registry: {left:?}");
}

/// With the network off a command keeps its own loopback and connected pairs, and makes no other
/// socket. `python3` is on every Linux test machine.
#[test]
fn fr_x9l_linux_network_off_is_strict() {
    let (_dir, root) = scratch();
    let listener = std::os::unix::net::UnixListener::bind(root.join("s")).unwrap();
    let script = r#"python3 - <<'E'
import socket as s
def t(name, f):
    try: f(); print(name, "ok")
    except OSError as e: print(name, e.errno)
def loopback():
    a = s.create_server(("127.0.0.1", 0)); b = s.create_connection(a.getsockname()); c, _ = a.accept()
    c.send(b"x"); assert b.recv(1) == b"x"
def pair():
    a, b = s.socketpair(); a.send(b"x"); assert b.recv(1) == b"x"
t("loopback", loopback)
t("pair", pair)
t("local", lambda: s.socket(s.AF_UNIX).connect("s"))
t("datagrams", lambda: s.socketpair(s.AF_UNIX, s.SOCK_DGRAM))
E"#;
    let sandbox = |network| Sandbox { read_all: true, paths: vec![entry(&root, Access::Write)], network, deny_read_globs: vec![] };
    let lines = |network| {
        let out = run(&Bubblewrap::new(), &sandbox(network), &root, script);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(lines(false), "loopback ok\npair ok\nlocal 1\ndatagrams 1\n");
    assert_eq!(lines(true), "loopback ok\npair ok\nlocal ok\ndatagrams ok\n");
    drop(listener);
}

/// The tools a build runs work with the network off.
#[test]
fn fr_x9l_linux_network_off_keeps_build_tools_working() {
    let (_dir, root) = scratch();
    let sandbox = Sandbox { read_all: true, paths: vec![entry(&root, Access::Write)], network: false, deny_read_globs: vec![] };
    let script = "set -e; export HOME=$PWD TMPDIR=$PWD CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}; \
        git init -q r; cd r; echo a > a; git add a; git -c user.name=t -c user.email=t@t commit -qm a; git log --oneline | grep -q a; \
        printf 'int main(void){return 0;}' > m.c; printf 'm: m.c\\n\\tcc -o m m.c\\n' > Makefile; make -s m; ./m; \
        python3 -c 'import subprocess; subprocess.run([\"true\"], check=True)'";
    let out = run(&Bubblewrap::new(), &sandbox, &root, script);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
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
    let state = state_dir();
    let context = RunContext { terminal: true, state_dir: Some(&state) };
    Bubblewrap::new().wrap_run(&sandbox, &mut command, &context).unwrap_or_else(|e| panic!("bwrap is required on Linux: {e}"));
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

#[test]
fn fr_x9l_linux_bwrap_denied_reads_fail_with_permission_denied() {
    let (_dir, root) = scratch();
    let proj = root.join("proj");
    let secrets = proj.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::write(proj.join("secret.txt"), "top-secret").unwrap();
    std::fs::write(secrets.join("k"), "top-secret").unwrap();
    let sandbox = Sandbox {
        read_all: true,
        paths: vec![entry(&proj, Access::Write), entry(&proj.join("secret.txt"), Access::Deny), entry(&secrets, Access::Deny)],
        network: false,
        deny_read_globs: vec![],
    };
    let enforcer = Bubblewrap::new();
    for script in ["cat secret.txt", "ls secrets"] {
        let out = run(&enforcer, &sandbox, &proj, script);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{script} succeeded: {}", String::from_utf8_lossy(&out.stdout));
        assert!(stderr.contains("Permission denied"), "{script}: {stderr}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("top-secret"));
    }
}

#[test]
fn fr_x9l_linux_registry_follows_the_node_state_dir_not_home() {
    let (_dir, root) = scratch();
    let proj = root.join("proj");
    std::fs::create_dir(&proj).unwrap();
    std::fs::write(proj.join("secret.txt"), "s").unwrap();
    let state = root.join("state");
    std::fs::create_dir(&state).unwrap();
    let home_registry = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ember/sandbox-placeholders"));
    let home_before = home_registry.as_ref().is_some_and(|p| p.exists());

    let sandbox = Sandbox {
        read_all: true,
        paths: vec![entry(&proj, Access::Write), entry(&proj.join(".codex"), Access::Read), entry(&proj.join("secret.txt"), Access::Deny)],
        network: false,
        deny_read_globs: vec![],
    };
    let mut command =
        CommandSpec { program: Program::Shell("true".into()), cwd: proj.clone(), env: Default::default(), env_clear: false };
    let context = RunContext { terminal: false, state_dir: Some(&state) };
    Bubblewrap::new().wrap_run(&sandbox, &mut command, &context).unwrap_or_else(|e| panic!("bwrap is required on Linux: {e}"));
    let Program::Argv(argv) = &command.program else { panic!("not wrapped") };
    let registry = registry_in(&state);
    assert!(registry.starts_with(&state), "{}", registry.display());
    assert!(registry.join("denied").is_file(), "the unreadable stand-in is in the state dir");
    let reg = registry.to_str().unwrap();
    assert_eq!(argv[1], SUPERVISOR_SUBCOMMAND);
    assert!(argv.windows(2).any(|w| w[0] == "--registry" && w[1] == reg), "{argv:?}");
    assert!(argv.iter().all(|a| !a.contains("/.ember/sandbox-placeholders")), "{argv:?}");
    assert_eq!(home_registry.as_ref().is_some_and(|p| p.exists()), home_before, "the run touched $HOME");

    // Without a state directory nothing is written anywhere and the run is refused.
    let mut command =
        CommandSpec { program: Program::Shell("true".into()), cwd: proj.clone(), env: Default::default(), env_clear: false };
    let refused = Bubblewrap::new().wrap(&sandbox, &mut command).unwrap_err();
    assert!(refused.reason.contains("state directory"), "{refused}");
}

/// A root node's sandbox in `root`: `proj` writable with `proj/secret.txt` denied, and a state
/// directory beside it.
fn root_node_layout(root: &Path) -> (PathBuf, PathBuf, Sandbox) {
    let proj = root.join("proj");
    std::fs::create_dir(&proj).unwrap();
    std::fs::write(proj.join("secret.txt"), "top-secret").unwrap();
    let state = root.join("state");
    std::fs::create_dir(&state).unwrap();
    let sandbox = Sandbox {
        read_all: true,
        paths: vec![entry(&proj, Access::Write), entry(&proj.join("secret.txt"), Access::Deny)],
        network: false,
        deny_read_globs: vec![],
    };
    (proj, state, sandbox)
}

/// Wraps `script` for a root node, in `proj`.
fn wrap_as_root(sandbox: &Sandbox, proj: &Path, state: &Path, script: &str) -> Result<Vec<String>, ember_platform::sandbox::Unavailable> {
    let mut command =
        CommandSpec { program: Program::Shell(script.into()), cwd: proj.to_path_buf(), env: Default::default(), env_clear: false };
    let context = RunContext { terminal: false, state_dir: Some(state) };
    Bubblewrap::new().wrap_run(sandbox, &mut command, &context)?;
    let Program::Argv(argv) = command.program else { panic!("not wrapped") };
    Ok(argv)
}

/// The first directory above `path` that a root node's namespace (uid and gid 65534, mapped to
/// root, with no capability over files of unmapped owners) cannot search, if any.
fn unsearchable_ancestor(path: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    path.ancestors().skip(1).find(|dir| {
        let meta = std::fs::metadata(dir).unwrap();
        let bit = if meta.uid() == 0 { 0o100 } else if meta.gid() == 0 { 0o010 } else { 0o001 };
        meta.mode() & bit == 0
    }).map(Path::to_path_buf)
}

/// Run as root by CI (`sudo`, with `EMBER_TEST_AS_ROOT=1`). A root node's command cannot read a
/// denied file, still writes its writable entry, and is not root inside. A project under a
/// directory its namespace cannot search (a 0700 directory of another user) is refused by name
/// before it runs. The real run stays in .scratch/; CI's root step makes the workspace's ancestors
/// searchable. Run as another user it has nothing to check, unless `EMBER_TEST_AS_ROOT` says it must be
/// root.
#[test]
fn fr_x9l_linux_root_node_cannot_read_denied_files_and_still_writes() {
    // SAFETY: geteuid has no preconditions.
    let is_root = unsafe { libc::geteuid() } == 0;
    if !is_root {
        assert!(std::env::var_os("EMBER_TEST_AS_ROOT").is_none(), "EMBER_TEST_AS_ROOT is set but this test is not running as root");
        return;
    }

    // A 0700 directory owned by another user (nobody): refused, naming it, before anything runs.
    let (_blocked_dir, blocked_root) = scratch();
    let blocked = blocked_root.join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    let (proj, state, sandbox) = root_node_layout(&blocked);
    std::os::unix::fs::chown(&blocked, Some(65534), Some(65534)).unwrap();
    std::fs::set_permissions(&blocked, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    assert_eq!(unsearchable_ancestor(&proj).as_deref(), Some(blocked.as_path()));
    let refused = wrap_as_root(&sandbox, &proj, &state, "true").expect_err("a sandbox its namespace cannot search was wrapped");
    assert!(refused.reason.contains(&*blocked.to_string_lossy()), "{refused}");

    // The same folder, now one that can be entered but not read (#1557): the installed bubblewrap
    // decides. Where it reads the folders above a path the run is refused by name, and elsewhere the
    // command starts.
    std::fs::set_permissions(&blocked, std::os::unix::fs::PermissionsExt::from_mode(0o711)).unwrap();
    let version = std::process::Command::new(Bubblewrap::new().program().unwrap()).arg("--version").output().unwrap();
    let version = String::from_utf8_lossy(&version.stdout).into_owned();
    match wrap_as_root(&sandbox, &proj, &state, "echo started") {
        Err(refused) => {
            assert!(reads_parent_folders(&version), "{version}: {refused}");
            assert!(refused.reason.contains(&*blocked.to_string_lossy()) && refused.reason.contains("0.13.1"), "{refused}");
        }
        Ok(argv) => {
            assert!(!reads_parent_folders(&version), "{version} was given a folder it cannot read");
            let out = std::process::Command::new(&argv[0]).args(&argv[1..]).current_dir(&proj).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "started", "{version}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
    std::os::unix::fs::chown(&blocked, Some(0), Some(0)).unwrap();

    // Under the repository's .scratch: the denial and the write, for real. CI's root step grants
    // search to others on each ancestor of the workspace, which the runner's home lacks.
    let (_dir, root) = scratch();
    assert_eq!(unsearchable_ancestor(&root.join("proj")), None, "{} is not searchable by a root node's sandbox", root.display());
    let (proj, state, sandbox) = root_node_layout(&root);
    let run_as_root = |script: &str| -> Output {
        let argv = wrap_as_root(&sandbox, &proj, &state, script).unwrap_or_else(|refused| {
            // A host that cannot drop root refuses with the reason; nothing runs unprotected.
            assert!(refused.reason.contains("root"), "{refused}");
            panic!("this CI host cannot drop root in the sandbox: {refused}");
        });
        assert!(argv.windows(5).any(|w| w == ["--unshare-user", "--uid", "65534", "--gid", "65534"]), "{argv:?}");
        std::process::Command::new(&argv[0]).args(&argv[1..]).current_dir(&proj).output().unwrap()
    };

    // The command starts (it prints first), and only then the read of the denied file fails.
    let read = run_as_root("echo started; cat secret.txt");
    let stdout = String::from_utf8_lossy(&read.stdout);
    let stderr = String::from_utf8_lossy(&read.stderr);
    assert_eq!(stdout.trim(), "started", "the command did not start: {stderr}");
    assert!(!read.status.success(), "root read a denied file: {stdout}");
    assert!(stderr.contains("secret.txt") && stderr.contains("Permission denied"), "{stderr}");

    let write = run_as_root("echo ok > written.txt && id -u");
    assert!(write.status.success(), "a root node's command could not write its writable entry: {}", String::from_utf8_lossy(&write.stderr));
    assert_eq!(std::fs::read_to_string(proj.join("written.txt")).unwrap(), "ok\n");
    assert_eq!(String::from_utf8_lossy(&write.stdout).trim(), "65534", "the command is not root inside");
}
