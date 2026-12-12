//! Packs the DarkPyonix theme into the VSIX the binary embeds (SPEC FR-W6 (2), #1235), so a
//! development build and a release carry the same file. `src/editor_settings.rs` includes it
//! with `include_bytes!` from `OUT_DIR`.

#[path = "build/theme_vsix.rs"]
mod theme_vsix;

use std::path::PathBuf;

fn main() {
    let crate_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"));
    let theme = crate_dir.join(theme_vsix::THEME_DIR);
    println!("cargo:rerun-if-changed={}", theme.display());
    println!("cargo:rerun-if-changed=build/theme_vsix.rs");
    let bytes = theme_vsix::pack(&theme).unwrap_or_else(|e| panic!("cannot pack the DarkPyonix theme VSIX: {e}"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo")).join(theme_vsix::FILE_NAME);
    std::fs::write(&out, bytes).unwrap_or_else(|e| panic!("cannot write {}: {e}", out.display()));
}
