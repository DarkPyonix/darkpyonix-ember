//! FR-L37 (#1398): the review hooks are read only in a `review-capture` build. Without the
//! feature the one reader answers `None`, and no production file reads a hook variable itself.

use std::path::Path;

use ember_client::app::capture;

/// How the hook variables' names start, as a source file writes them.
const HOOKS: [&str; 5] = [
    "\"EMBER_CR_",
    "\"EMBER_EDITOR_SETTINGS",
    "\"EMBER_EDITOR_LANG_SHEET",
    "\"EMBER_EDITOR_TERMINAL",
    "\"EMBER_EDITOR_DEMO_",
];

#[cfg(not(feature = "review-capture"))]
#[test]
fn fr_l37_a_plain_build_reads_no_hook() {
    // SAFETY: this test binary sets and reads the variable on one thread.
    unsafe { std::env::set_var("EMBER_CR_ROUTE", "vcs") };
    assert_eq!(capture::env("EMBER_CR_ROUTE"), None);
    const { assert!(!capture::ON) };
    unsafe { std::env::remove_var("EMBER_CR_ROUTE") };
}

#[cfg(feature = "review-capture")]
#[test]
fn fr_l37_a_capture_build_reads_the_hook() {
    // SAFETY: as above.
    unsafe { std::env::set_var("EMBER_CR_ROUTE", "vcs") };
    assert_eq!(capture::env("EMBER_CR_ROUTE").as_deref(), Some("vcs"));
    unsafe { std::env::remove_var("EMBER_CR_ROUTE") };
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read src") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn fr_l37_review_hooks_read_only_in_capture_builds() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut found = Vec::new();
    for file in files {
        // Whitespace is dropped, so a call broken over lines is seen too.
        let text: String = std::fs::read_to_string(&file)
            .expect("read")
            .split_whitespace()
            .collect();
        for hook in HOOKS {
            for call in ["env::var(", "env::var_os("] {
                if text.contains(&format!("{call}{hook}")) {
                    found.push(format!("{}: {call}{hook}", file.display()));
                }
            }
        }
        // A debug build is a build for developers, not for captures: it opens no sample either.
        if text.contains("cfg!(debug_assertions)") || text.contains("cfg(debug_assertions)") {
            found.push(format!("{}: debug_assertions", file.display()));
        }
    }
    assert!(found.is_empty(), "read outside app::capture:\n{}", found.join("\n"));
}
