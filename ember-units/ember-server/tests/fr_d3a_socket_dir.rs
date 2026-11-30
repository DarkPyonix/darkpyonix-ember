//! FR-D3a: an over-long socket directory fails a shim start with the driver's error naming the
//! path and the limit, never with "ended before it was ready".
//!
//! One test in this file on purpose: it sets `EMBER_SOCKET_DIR` for the whole test process, which
//! no other test may share.

#![cfg(unix)]

use std::path::{Path, PathBuf};

use ember_server::session_shim::{spawn_shim, ShimSpec, SHIM_ERROR_PREFIX};

#[tokio::test]
async fn fr_d3a_over_long_socket_dir_fails_the_shim_start_with_the_limit() {
    let max = ember_platform::socket::max_path_len();
    let long = PathBuf::from(format!("/{}", "s".repeat(max)));
    std::env::set_var(ember_platform::socket::DIR_ENV, &long);
    let shims = tempfile::tempdir().unwrap();
    let spec = ShimSpec {
        session: "over-long".into(),
        program: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shim/fake-agent.sh"),
        args: Vec::new(),
        cwd: shims.path().to_path_buf(),
        env: Vec::new(),
        mem_limit_bytes: None,
        mem_poll_ms: None,
        linger_secs: Some(1),
    };
    let shim = PathBuf::from(env!("CARGO_BIN_EXE_ember-shim"));

    // The server side refuses before it starts anything.
    let err = match spawn_shim(&shim, shims.path(), None, &spec).await {
        Ok(_) => panic!("an over-long socket path cannot start a shim"),
        Err(e) => format!("{e:#}"),
    };
    assert!(err.contains(&long.display().to_string()), "{err}");
    assert!(err.contains(&format!("limit of {max} bytes")), "{err}");
    assert!(!err.contains("ended before it was ready"), "{err}");
    assert!(!long.exists());

    // The shim binary itself reports the same error on stdout, where the server reads it.
    let out = std::process::Command::new(&shim)
        .args(["--dir", &shims.path().to_string_lossy(), "--id", "over-long"])
        .env(ember_platform::socket::DIR_ENV, &long)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with(SHIM_ERROR_PREFIX), "{stdout}");
    assert!(stdout.contains(&format!("limit of {max} bytes")), "{stdout}");
}
