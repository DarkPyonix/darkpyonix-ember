//! NFR-L2 (E1 made testable): the launcher and conversation UI never allocate a webview.
//! Per INTENT D44 Option A and SPEC FR-E8: only the editor window's webview host module
//! may interface with platform webviews for extension content.
//!
//! Fails if any webview crate is in this crate's dependency graph with the default features
//! (every target platform), or if a webview API is named in the crate's sources. The same check
//! runs without building in `.github/scripts/checks/check-no-webview.sh` (CI).
//!
//! The client is one crate (INTENT D58). The standalone IDE window host is its feature
//! `ide-webview` (`src/ide_webview/` and the `ember-ide-webview` binary), off by default: the
//! webview crates are optional dependencies that only that feature turns on, so the launcher
//! binary `ember-app` never links them. The sources that may name a webview API are that module
//! and its binary, the message protocol it speaks (`src/bridge/`, which links no webview), and
//! the editor's webview host model (`src/editor/webview/`, `src/app/ui/editor_webview*`, INTENT
//! D44 Option A, SPEC FR-E8).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Crates that embed a browser engine (or exist to drive one).
const BANNED_CRATES: &[&str] = &[
    "wry",
    "tauri",
    "webview2",
    "webview2-com",
    "webview2-com-sys",
    "webkit2gtk",
    "webkit2gtk-sys",
    "javascriptcore-rs",
    "objc2-web-kit",
    "web-view",
    "webview-sys",
    "dioxus-desktop",
    "dioxus-mobile",
    "cef",
];

/// Webview APIs, as source text.
const BANNED_APIS: &[&str] = &[
    "WKWebView",
    "WebView2",
    "ICoreWebView2",
    "android.webkit.WebView",
    "android/webkit/WebView",
    "webkit2gtk",
    "WebKitGTK",
    "wry::",
    "tauri::",
    "dioxus_desktop",
];

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn banned_crate(name: &str) -> bool {
    BANNED_CRATES.iter().any(|b| name == *b || name.starts_with(&format!("{b}-")) || name.starts_with(&"tauri-".to_string()))
}

/// Package names in the dependency graph resolved with the default features (all platforms, all
/// edge kinds). `cargo metadata` lists only the dependencies the selected features turn on, so
/// the optional webview crates of the `ide-webview` feature are not in it.
fn resolved_packages() -> Vec<String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--offline", "--manifest-path"])
        .arg(manifest_dir().join("Cargo.toml"))
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("cargo metadata JSON");
    v["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .filter_map(|p| p["name"].as_str().map(str::to_string))
        .collect()
}

/// The folders under `src/` that may name a webview API (see the module doc).
const ALLOWED_DIRS: &[&str] = &["src/ide_webview", "src/bridge", "src/editor/webview", "src/app/ui/editor_webview"];
/// The files that may.
const ALLOWED_FILES: &[&str] = &["src/bin/ember-ide-webview.rs", "src/app/ui/editor_webview.rs"];

fn allowed(path: &Path, list: &[&str]) -> bool {
    let root = manifest_dir();
    list.iter().any(|a| path == root.join(a))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if allowed(&p, ALLOWED_DIRS) {
                continue;
            }
            rust_files(&p, out);
        } else if allowed(&p, ALLOWED_FILES) {
            continue;
        } else if p.extension().is_some_and(|x| x == "rs") || p.file_name().is_some_and(|n| n == "Cargo.toml") {
            out.push(p);
        }
    }
}

#[test]
fn nfr_l2_no_webview_crate_in_dependency_graph() {
    let packages = resolved_packages();
    assert!(packages.iter().any(|p| p == "dioxus-compose"), "dioxus-compose should be in the graph: {packages:?}");
    let hits: Vec<&String> = packages.iter().filter(|p| banned_crate(p)).collect();
    assert!(hits.is_empty(), "webview crates in ember-client's default-feature dependency graph (NFR-L2): {hits:?}");
}

#[test]
fn nfr_l2_no_webview_api_in_sources() {
    let root = manifest_dir();
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    assert!(files.len() > 10, "expected to scan the client sources, found {files:?}");
    for kept in ["src/app/mod.rs", "src/core/mod.rs", "src/gateway/mod.rs"] {
        assert!(files.contains(&root.join(kept)), "{kept} is not scanned");
    }
    assert!(!files.iter().any(|f| f.starts_with(root.join("src/ide_webview"))), "the ide-webview module is exempt");
    let mut hits = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        for (n, line) in text.lines().enumerate() {
            for api in BANNED_APIS {
                if line.contains(api) {
                    hits.push(format!("{}:{}: {api}", f.display(), n + 1));
                }
            }
        }
    }
    assert!(hits.is_empty(), "webview APIs referenced from launcher-process code (NFR-L2):\n{}", hits.join("\n"));
}

/// SPEC FR-L41.4: only the web screen window names the toolkit's web view.
#[test]
fn nfr_l2_the_toolkits_web_view_is_the_web_windows_only() {
    let root = manifest_dir();
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let view = root.join("src/web_window/view.rs");
    assert!(files.contains(&view), "the view is scanned for platform webviews too");
    for f in files.iter().filter(|f| **f != view) {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        assert!(!text.contains("compose_rust::web_view") && !text.contains("WebView!"), "{}", f.display());
    }
}

#[test]
fn banned_list_matches_what_it_should() {
    assert!(banned_crate("wry"));
    assert!(banned_crate("webview2-com-macros"));
    assert!(banned_crate("tauri-runtime-wry"));
    assert!(banned_crate("dioxus-desktop"));
    assert!(!banned_crate("dioxus-compose"));
    assert!(!banned_crate("reqwest"));
}

/// The webview crates are in the manifest only as optional dependencies of the `ide-webview`
/// feature, and that feature is not a default one.
#[test]
fn nfr_l2_webview_crates_are_optional_and_off_by_default() {
    let manifest = std::fs::read_to_string(manifest_dir().join("Cargo.toml")).unwrap();
    let mut in_deps = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_deps = t.ends_with("dependencies]");
            continue;
        }
        if !in_deps || t.starts_with('#') {
            continue;
        }
        let Some((name, rest)) = t.split_once('=') else { continue };
        if banned_crate(name.trim()) {
            assert!(rest.contains("optional = true"), "{name} must be optional (feature ide-webview): {line}");
        }
    }
    let default = manifest.lines().find(|l| l.trim_start().starts_with("default = [")).expect("a default feature list");
    assert!(!default.contains("ide-webview"), "{default}");
    // The toolkit's web view (SPEC FR-L41.4): only the web screen window's feature turns it on.
    assert!(!default.contains("web-window"), "{default}");
    let on: Vec<&str> = manifest
        .lines()
        .filter(|l| !l.trim_start().starts_with('#') && (l.contains("compose/webview") || l.contains("compose-rust/webview")))
        .collect();
    assert_eq!(on, ["web-window = [\"ui\", \"dioxus-compose/webview\"]"]);
    assert!(manifest.contains("required-features = [\"web-window\"]"), "the ember-web-window binary needs its feature");
    assert!(manifest.contains("required-features = [\"ide-webview\"]"), "the ember-ide-webview binary needs its feature");
}

/// Kotlin and Java names of a platform webview.
const ANDROID_WEBVIEW: &[&str] = &["android.webkit", "android/webkit", "WebView"];

fn android_webview_hits(dir: &Path) -> Vec<String> {
    let mut hits = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return hits };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            // The IDE screen's own Activity is the one place a webview may be named.
            if path.file_name().is_some_and(|n| n == "ide") {
                continue;
            }
            hits.extend(android_webview_hits(&path));
        } else if path.extension().is_some_and(|x| x == "kt" || x == "java") {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            for (i, line) in text.lines().enumerate() {
                if ANDROID_WEBVIEW.iter().any(|w| line.contains(w)) {
                    hits.push(format!("{}:{}: {line}", path.display(), i + 1));
                }
            }
        }
    }
    hits
}

#[test]
fn fr_w5i_android_launcher_sources_name_no_webview() {
    let hits = android_webview_hits(&manifest_dir().join("android"));
    assert!(hits.is_empty(), "the Android launcher names a webview (only android/ide/ may):\n{}", hits.join("\n"));
}

#[test]
fn fr_w5i_the_android_check_catches_a_webview_in_main_activity() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fr-w5i-probe");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ide")).unwrap();
    std::fs::write(dir.join("MainActivity.kt"), "import android.webkit.WebView\n").unwrap();
    std::fs::write(dir.join("ide/IdeActivity.kt"), "import android.webkit.WebView\n").unwrap();
    let hits = android_webview_hits(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!(hits[0].contains("MainActivity.kt"));
}

#[test]
fn fr_w5i_the_ci_check_scans_the_android_sources() {
    let script = std::fs::read_to_string(manifest_dir().join("../../.github/scripts/checks/check-no-webview.sh")).unwrap();
    assert!(script.contains(r#"find "$crate/android""#) && script.contains("'*.kt'"));
}
