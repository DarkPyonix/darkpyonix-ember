//! The iOS entry. iOS starts an application bundle at a C `main`
//! (`ios/main.c`), which calls the `compose_rust_ios_main` that [`compose_rust::ios_main!`]
//! declares below. The Rust staticlib and the renderer's Kotlin/Native archive are linked into
//! that one executable by `scripts/build-ios.sh`, so there is no Activity and no loader: the
//! Rust side owns the loop the way it does on a desktop.
//!
//! Only the entry and the paths are platform code here; back is the toolkit's `BackRequested`
//! ([`crate::app::ui::back`]), and the safe areas are the renderer's. The toolkit's macro
//! decides where the entry is exported, so this file has no OS condition of its own (OS
//! differences belong to the platform driver).
//!
//! Everything comes from the launch environment, so nothing here calls a platform function:
//! iOS sets `HOME` to the app's container, and the data directory is its
//! `Library/Application Support`. A debug build keeps the launch settings `simctl launch`
//! passes (`SIMCTL_CHILD_EMBER_CR_SHELL=dark` arrives as `EMBER_CR_SHELL=dark`), and a release
//! build removes them before anything reads them. The screens are the desktop's.

use std::path::PathBuf;

use crate::app::config::AppConfig;

/// The settings a debug build accepts from the launch environment. Each is one the Android
/// Activity also takes from its intent ([`crate::app::android::INTENT_SETTINGS`]).
pub const LAUNCH_SETTINGS: [&str; 3] = ["EMBER_SERVER_URL", "EMBER_CR_SHELL", "EMBER_CR_ROUTE"];

/// The launch settings a build keeps: every one in a debug build, none in a release build.
pub fn kept_settings(debug: bool) -> &'static [&'static str] {
    if debug { &LAUNCH_SETTINGS } else { &[] }
}

/// The app's data directory: `Library/Application Support` in the container `HOME` names.
/// The container is already the app's own, so no `ember/` level is added (as on Android).
pub fn data_dir(home: &str) -> PathBuf {
    let home = home.trim_end_matches('/');
    let home = if home.is_empty() { "/" } else { home };
    PathBuf::from(home).join("Library").join("Application Support")
}

/// The configuration for an iOS launch from the container's `HOME` and the launch
/// environment's server URL, resolved exactly as the desktop resolves `EMBER_DATA_DIR` and
/// `EMBER_SERVER_URL`. Pure, for tests.
pub fn config_for(home: &str, server_url: Option<String>) -> AppConfig {
    AppConfig::from_values(server_url, Some(data_dir(home)), None)
}

/// The name compose-rust's `renderer-dev` release gives the iOS renderer XCFramework for a
/// schema hash. `scripts/build-ios.sh` downloads this asset for the pinned compose-rust's
/// `schema-hash.txt`.
pub fn renderer_asset(schema_hash: u64) -> String {
    format!("compose-rust-renderer-schema-{schema_hash:016x}-ios.tar.gz")
}

/// What `compose_rust_ios_main` runs: the environment first, then the services, then the
/// shell's own builder and root, the ones the desktop binary and the Android entry open with.
/// It is built on every OS so the desktop build type checks it.
pub fn launch() {
    for name in LAUNCH_SETTINGS {
        if !kept_settings(cfg!(debug_assertions)).contains(&name) {
            // SAFETY: this runs first in the process's `main`, before the runtime, the
            // renderer or anything else has started a thread that could read the environment.
            unsafe { std::env::remove_var(name) };
        }
    }
    if let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) {
        let dir = data_dir(&home);
        // A new container has no Application Support directory until the app makes one.
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("ember-app: cannot create the data directory {}: {e}", dir.display());
        }
        // SAFETY: as above, no other thread exists yet.
        unsafe { std::env::set_var("EMBER_DATA_DIR", &dir) };
    }
    crate::app::prepare(crate::app::config::AppPlatform::Ios);
    crate::app::bridge::start_shared();
    let pref = crate::app::ui::cr::shell::requested()
        .unwrap_or_else(|| crate::app::services::services().initial_prefs.theme);
    let (builder, root) = crate::app::ui::cr::shell::launch_parts(pref);
    builder.launch_runtime(dioxus_compose::composition_runtime(root));
}

compose_rust::ios_main!(launch);

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/var/mobile/Containers/Data/Application/0F1E2D3C";

    #[test]
    fn fr_l36_1_ios_entry_settings_resolve_to_the_desktop_app_config() {
        let support = PathBuf::from(format!("{HOME}/Library/Application Support"));
        assert_eq!(data_dir(HOME), support);
        assert_eq!(data_dir(&format!("{HOME}/")), support);
        let c = config_for(HOME, None);
        assert_eq!(c.server_url, crate::app::config::DEFAULT_SERVER_URL);
        assert_eq!(c.prefs_path(), Some(support.join("prefs.json")));
        assert_eq!(c.cache_path(), Some(support.join("client-cache.json")));
        let c = config_for(HOME, Some(" http://mini.local:8740/ ".into()));
        assert_eq!(c.server_url, "http://mini.local:8740");
        // The same resolution the desktop does from EMBER_DATA_DIR and EMBER_SERVER_URL.
        assert_eq!(c, AppConfig::from_values(Some("http://mini.local:8740".into()), Some(support), None));
    }

    #[test]
    fn fr_l36_1_release_build_ignores_launch_settings() {
        assert!(kept_settings(false).is_empty(), "a release build keeps no launch setting");
        assert_eq!(kept_settings(true), &LAUNCH_SETTINGS);
        for name in LAUNCH_SETTINGS {
            assert!(crate::app::android::INTENT_SETTINGS.contains(&name), "{name} is an Android setting too");
        }
        assert!(!LAUNCH_SETTINGS.contains(&"EMBER_DEMO_DATA"), "there is no demo data to ask for");
        // The entry removes what it does not keep before `prepare` reads the environment.
        let source = include_str!("ios.rs");
        let entry = source.split("pub fn launch()").nth(1).unwrap();
        let removal = entry.find("remove_var(name)").expect("the entry removes launch settings");
        let prepare = entry.find("crate::app::prepare(").expect("the entry prepares the app");
        assert!(removal < prepare, "settings are removed before anything reads them");
        assert!(entry.contains("kept_settings(cfg!(debug_assertions))"));
    }

    #[test]
    fn fr_l36_1_info_plist_has_the_keys_compose_needs() {
        let plist = include_str!("../../ios/Info.plist");
        for key in [
            "<key>CADisableMinimumFrameDurationOnPhone</key><true/>",
            "<key>UILaunchScreen</key><dict/>",
            "<key>CFBundleIdentifier</key><string>@BUNDLE_ID@</string>",
            "<key>CFBundleExecutable</key><string>@EXECUTABLE@</string>",
            "<key>MinimumOSVersion</key><string>15.0</string>",
            "<key>LSRequiresIPhoneOS</key><true/>",
        ] {
            assert!(plist.contains(key), "Info.plist is missing {key}");
        }
        // iPhone and iPad, one UI.
        assert!(plist.contains("<key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>"));
        let script = include_str!("../../scripts/build-ios.sh");
        for placeholder in ["@BUNDLE_ID@", "@EXECUTABLE@", "@NAME@", "@VERSION@"] {
            assert!(plist.contains(placeholder), "{placeholder} is not in the template");
            assert!(script.contains(placeholder), "build-ios.sh does not fill {placeholder}");
        }
        assert!(script.contains("--bundle-id"), "the bundle id is a parameter");
        assert!(script.contains("-Wl,-export_dynamic"), "the renderer finds the Host's functions with dlsym");
        assert!(script.contains("ios/main.c"));
        let main = include_str!("../../ios/main.c");
        assert!(main.contains("return compose_rust_ios_main();"));
    }

    #[test]
    fn fr_l36_1_renderer_matches_the_pinned_schema() {
        assert_eq!(renderer_asset(0x7ad6_1ec8_fb10_0cee), "compose-rust-renderer-schema-7ad61ec8fb100cee-ios.tar.gz");
        assert_eq!(renderer_asset(0x0a), "compose-rust-renderer-schema-000000000000000a-ios.tar.gz");
        // The schema this build is compiled against names the asset; compose-rust's build
        // script already checks that SCHEMA_HASH equals the schema-hash.txt the script reads.
        let ours = renderer_asset(compose_rust::SCHEMA_HASH);
        assert!(ours.contains(&format!("{:016x}", compose_rust::SCHEMA_HASH)));
        let script = include_str!("../../scripts/build-ios.sh");
        assert!(script.contains("schema-hash.txt"), "the hash comes from the pinned compose-rust");
        assert!(script.contains("compose-rust-renderer-schema-${digits}-ios.tar.gz"));
        assert!(script.contains(".sha256"), "the download is checked against its checksum");
        assert!(script.contains("cargo metadata --locked"), "the compose-rust is the one Cargo.lock pins");
        for build in ["build-ios.sh --target", "gradle", "amper", "./kotlin"] {
            assert!(!script.to_lowercase().contains(build), "Ember never builds the renderer ({build})");
        }
    }
}
