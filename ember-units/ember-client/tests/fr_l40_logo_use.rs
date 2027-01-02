//! FR-L40 test (1) (#1177): where the DarkPyonix logo appears.
//!
//! The app bar (the console's brand block, `src/app/ui/cr/shell.rs` `Brand`) draws the simplified mark
//! `assets/brand/mark-simple.svg`. The full logo (`mark.svg`, `mark-sm.svg`) is drawn only at the
//! Ember editor's top left, whose `icon:mark` image `src/app/ui/editor_icons.rs` resolves. The app icon
//! (`app-icon.svg`, `favicon.svg`) goes only to the icon bundle the release workflow packs and,
//! as `app-icon.png`, to the icon of the running windows; no screen draws it. This
//! scans the sources as text, so it needs no renderer.

use std::path::{Path, PathBuf};

fn app_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read src dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The source files (relative to `src/`, with `/` separators) whose text contains `needle`.
fn files_naming(needle: &str) -> Vec<String> {
    let src = app_dir().join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut hits: Vec<String> = files
        .iter()
        .filter(|f| std::fs::read_to_string(f).expect("read source").contains(needle))
        .map(|f| f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    hits.sort();
    hits
}

/// The files that may draw the full logo: the editor top bar's image resolver.
const EDITOR_TOP_BAR: &[&str] = &["app/ui/editor_icons.rs"];

#[test]
fn fr_l40_full_logo_only_in_the_editor_top_bar() {
    for asset in ["brand/mark.svg", "brand/mark-sm.svg"] {
        for file in files_naming(asset) {
            assert!(
                EDITOR_TOP_BAR.contains(&file.as_str()),
                "src/{file} names the full logo {asset}; only the editor's top left may draw it (FR-L40)"
            );
        }
    }
    // The editor top bar still draws it.
    assert_eq!(files_naming("brand/mark-sm.svg"), vec!["app/ui/editor_icons.rs".to_string()]);
    let workbench = std::fs::read_to_string(app_dir().join("src/app/ui/editor_workbench.rs")).unwrap();
    assert!(workbench.contains("src: \"icon:mark\""), "the editor top bar lost its logo image");
}

#[test]
fn fr_l40_app_icon_only_in_the_icon_bundle() {
    for asset in ["brand/app-icon.svg", "brand/app-icon.ico", "brand/favicon.svg"] {
        assert!(
            files_naming(asset).is_empty(),
            "a screen names the app icon {asset}: {:?} (FR-L40: it is the taskbar/dock icon only)",
            files_naming(asset)
        );
    }
    // The PNG is also the icon of the running windows: one constant, read only where a window
    // is described (`window_chrome_for`), never drawn by a screen.
    assert_eq!(files_naming("brand/app-icon.png"), vec!["app/ui/cr/shell.rs".to_string()]);
    let cr_shell = std::fs::read_to_string(app_dir().join("src/app/ui/cr/shell.rs")).unwrap();
    let start = cr_shell.find("pub fn window_chrome_for(").expect("window_chrome_for");
    let end = start + cr_shell[start..].find("\n}\n").expect("end of window_chrome_for");
    assert!(cr_shell[start..end].contains(".with_icon(compose_rust::asset(compose_rust::schema::AssetKind::Png, APP_ICON_PNG))"));
    // The icon bundle is Dioxus.toml's [bundle] icon: app-icon.png and app-icon.ico, rendered from
    // app-icon.svg, which every packager reads. The Linux packagers take only hicolor sizes (16 to
    // 512 px), so the release workflow passes them app-icon-512.png, the same icon at 512 px.
    let dioxus = std::fs::read_to_string(app_dir().join("Dioxus.toml")).expect("Dioxus.toml");
    assert!(
        dioxus.contains("icon = [\"assets/brand/app-icon.png\", \"assets/brand/app-icon.ico\"]"),
        "the package icon bundle no longer names app-icon.png and app-icon.ico"
    );
    let workflow = app_dir().join("../../.github/workflows/publish-release.yml");
    let workflow = std::fs::read_to_string(workflow).expect("publish-release.yml");
    assert!(
        workflow.contains("--icon ember-units/ember-client/assets/brand/app-icon-512.png"),
        "the release workflow no longer gives the Linux packagers app-icon-512.png"
    );
    assert!(
        !workflow.contains("--icon ember-units/ember-client/assets/brand/app-icon.png"),
        "a Linux packager is given the 1024 px app-icon.png, which packager-linux refuses"
    );
    assert!(app_dir().join("assets/brand/app-icon-512.png").is_file(), "app-icon-512.png missing");
}

#[test]
fn fr_l40_app_bar_draws_the_simplified_mark() {
    assert_eq!(files_naming("brand/mark-simple.svg"), vec!["app/ui/shell.rs".to_string()]);
    let cr_shell = std::fs::read_to_string(app_dir().join("src/app/ui/cr/shell.rs")).unwrap();
    let start = cr_shell.find("pub fn Brand(").expect("the app bar's Brand block");
    let end = start + cr_shell[start..].find("\n}\n").expect("end of Brand");
    let brand = &cr_shell[start..end];
    let mark = cr_shell.split("pub fn BrandMark(").nth(1).expect("the mark").split("\n}\n").next().unwrap();
    assert!(
        brand.contains("LogoButton(") && mark.contains("NavIcon(MARK_SIMPLE_SVG, argb, size)"),
        "the app bar does not draw the simplified mark"
    );
    assert!(!brand.contains("MARK_SM_SVG") && !brand.contains("mark_svg_for"), "the app bar draws the full logo");
}

#[test]
fn fr_l40_brand_assets_are_svg() {
    let brand = app_dir().join("assets/brand");
    for name in ["mark-simple.svg", "mark.svg", "mark-sm.svg", "app-icon.svg", "favicon.svg"] {
        let svg = std::fs::read_to_string(brand.join(name)).expect(name);
        assert!(svg.trim_start().starts_with("<svg"), "{name} is not an SVG");
        assert!(svg.contains("</svg>"), "{name} is not closed");
    }
    // The simplified mark is one flat colour the app tints (no gradient of the full logo).
    let simple = std::fs::read_to_string(brand.join("mark-simple.svg")).unwrap();
    assert!(simple.contains("currentColor"));
    assert!(!simple.contains("linearGradient"));
}
