use super::*;
use std::ffi::OsString;

fn executable(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, b"fixture").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

fn node_path(dirs: &[&Path]) -> OsString {
    std::env::join_paths(dirs).unwrap()
}

#[test]
fn fr_x8_node_override_precedes_path() {
    let node = tempfile::tempdir().unwrap();
    let _on_path = executable(node.path(), "gh");
    let overridden = executable(node.path(), "node-gh");
    let path = node_path(&[node.path()]);
    assert_eq!(
        resolve("gh", Some(overridden.as_os_str()), Some(&path)),
        Ok(ResolvedCli {
            path: overridden,
            source: ResolutionSource::Override
        })
    );
}

#[test]
fn fr_x8_node_path_order_selects_the_executable() {
    let server = tempfile::tempdir().unwrap();
    let node = tempfile::tempdir().unwrap();
    let expected = executable(node.path(), "gh");
    executable(server.path(), "gh");
    let path = node_path(&[node.path(), server.path()]);
    assert_eq!(
        resolve("gh", Some(OsStr::new("missing-node-override")), Some(&path)),
        Ok(ResolvedCli {
            path: expected,
            source: ResolutionSource::Path
        })
    );
}

#[test]
fn fr_x8_missing_cli_has_a_typed_result() {
    let node = tempfile::tempdir().unwrap();
    std::fs::create_dir(node.path().join("gh")).unwrap();
    let path = node_path(&[node.path()]);
    assert_eq!(
        resolve("gh", None, Some(&path)),
        Err(CliLookupError::NotFound {
            command: "gh".into()
        })
    );
    assert_eq!(
        resolve("../gh", None, Some(&path)),
        Err(CliLookupError::InvalidCommand)
    );
}

#[cfg(unix)]
#[test]
fn fr_x8_never_selects_a_non_executable_file() {
    let node = tempfile::tempdir().unwrap();
    std::fs::write(node.path().join("gh"), b"not executable").unwrap();
    let path = node_path(&[node.path()]);
    assert!(matches!(
        resolve("gh", None, Some(&path)),
        Err(CliLookupError::NotFound { .. })
    ));
}

#[test]
fn fr_x8_an_invalid_override_variable_is_rejected() {
    assert_eq!(
        resolve_registered_cli("gh", Some("INVALID=ENV")),
        Err(CliLookupError::InvalidOverrideVariable)
    );
}

#[cfg(unix)]
#[test]
fn fr_x8_selected_path_runs_the_node_tool() {
    let node = tempfile::tempdir().unwrap();
    let selected = executable(node.path(), "test-tool");
    std::fs::write(&selected, b"#!/bin/sh\nprintf node-tool\n").unwrap();
    let path = node_path(&[node.path()]);
    let resolved = resolve("test-tool", None, Some(&path)).unwrap();
    let output = std::process::Command::new(&resolved.path).output().unwrap();
    assert_eq!(resolved.path, selected);
    assert!(output.status.success());
    assert_eq!(output.stdout, b"node-tool");
}
