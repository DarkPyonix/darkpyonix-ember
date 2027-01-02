//! Build settings of the desktop program.
//!
//! Windows gives a program's main thread 1 MiB of stack unless the executable says otherwise;
//! macOS and Linux give 8 MiB. The renderer runs on the main thread and recurses deeply while it
//! composes and lays out a screen, so Ember v0.1.0 ended on Windows right after its window opened:
//! "thread 'main' has overflowed its stack" (exception 0xc00000fd, #880). The executable therefore
//! reserves [`STACK_BYTES`]. Reserved address space costs no memory until it is touched.
//!
//! Only binaries get the argument: the library is also built as a `cdylib` for Android, where the
//! host process owns its threads.
//!
//! On Windows the crate also links `advapi32`. The WebView2 loader objects of `webview2-com-sys`
//! (feature `ide-webview`) call registry and event tracing functions (`RegOpenKeyExW`,
//! `EventRegister` and others) that live there, and nothing else puts the library on the link
//! line, so `ember-ide-webview` failed with LNK2019 on MSVC (#1165). It is a system library, so
//! linking it in builds without the feature costs nothing.
//!
//! With MSVC, which the released program is built with, the binaries also carry the app icon
//! (`build/windows_icon.rs`, FR-L40, #1448). MinGW's linker takes no `.res` file, so a MinGW build
//! has none.

#[path = "build/windows_icon.rs"]
mod windows_icon;

const APP_ICON: &str = "assets/brand/app-icon.ico";

/// 64 MiB. The overflow was seen with a Windows renderer that was a Kotlin/Native debug build,
/// whose frames are large. The renderer is a release build now; how much stack it needs is not
/// measured. 64 MiB also tells
/// a deep but finite recursion (the app then runs) from an unbounded one (it still overflows).
const STACK_BYTES: u64 = 64 * 1024 * 1024;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os != "windows" {
        return;
    }
    println!("cargo:rustc-link-lib=advapi32");
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if env == "msvc" {
        println!("cargo:rustc-link-arg-bins=/STACK:{STACK_BYTES}");
        println!("cargo:rerun-if-changed=build/windows_icon.rs");
        println!("cargo:rerun-if-changed={APP_ICON}");
        let ico = std::fs::read(APP_ICON).unwrap_or_else(|e| panic!("cannot read {APP_ICON}: {e}"));
        let resource = windows_icon::icon_resource(&ico).unwrap_or_else(|| panic!("{APP_ICON} is not an icon file"));
        let path = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR")).join("app-icon.res");
        std::fs::write(&path, resource).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
        println!("cargo:rustc-link-arg-bins={}", path.display());
    } else {
        println!("cargo:rustc-link-arg-bins=-Wl,--stack,{STACK_BYTES}");
    }
}
