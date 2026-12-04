//! The Android entry (FR-L36). Android runs no `main` of ours: the Activity
//! (`android/MainActivity.kt`) owns the process and the frame loop, loads this crate's cdylib,
//! and the toolkit's `JNI_OnLoad` calls the entry point declared here.
//!
//! Only the entry, the paths and the battery saver are platform code; back is the toolkit's
//! `BackRequested` ([`crate::app::ui::back`]). The toolkit's macro decides where the entry is
//! exported, so this file has no OS condition of its own (SPEC `FR-D3`). The Activity sets `EMBER_DATA_DIR`
//! to the application's files directory before it loads the library, and in a debuggable
//! build copies the launching intent's `EMBER_*` string extras into the environment, so the
//! settings below are read exactly as the desktop reads them ([`crate::app::config::AppConfig`],
//! [`crate::app::demo`], `EMBER_CR_SHELL`, `EMBER_CR_ROUTE`). The screens are the desktop's.

use std::path::PathBuf;

use ember_network::transport::PowerState;

use crate::app::config::AppConfig;
use crate::core::client::{Client, Power};

/// The string extras a debuggable build accepts from the launching intent, each under the
/// name of the environment variable it becomes. The Activity carries the same list.
pub const INTENT_SETTINGS: [&str; 4] =
    ["EMBER_DEMO_DATA", "EMBER_SERVER_URL", "EMBER_CR_SHELL", "EMBER_CR_ROUTE"];

/// The configuration for an Android launch: the application's files directory is the data
/// directory itself (the sandbox is already the app's own, so no `ember/` level is added),
/// and the server URL is the intent's or the default. Pure, for tests.
pub fn config_for(files_dir: &str, server_url: Option<String>) -> AppConfig {
    AppConfig::from_values(server_url, Some(PathBuf::from(files_dir)), None)
}

/// The transport's power state for an Activity in the background or not, with the battery saver
/// on or off. The battery saver wins: a device that saves power gets no keepalives even in the
/// foreground. Pure, for tests; the client keeps the same rule.
pub fn power_state_for(background: bool, power_save: bool) -> PowerState {
    Power { background, device_saves_power: power_save }.state()
}

/// The Activity stopped (`background`) or started again: push pauses in the background and
/// resumes, catching up on what was missed, in the foreground. The battery saver is reported
/// first, so the power state the transport gets is already the right one.
pub fn apply_lifecycle(client: &Client, background: bool, power_save: bool) {
    client.set_device_saves_power(power_save);
    if background {
        client.pause_push();
    } else {
        client.resume_push();
    }
}

/// The entry [`compose_rust_android_main`] calls. It is built on every OS so the desktop build
/// type checks it.
pub mod entry {
    use crate::app::services::services;
    use crate::app::ui::cr::shell;

    /// Services first, then the shell's own builder and root: the theme, fonts and root are the
    /// ones the desktop binary opens with. An open editor fills the one window.
    pub fn builder() -> (compose_rust::LaunchBuilder, fn()) {
        crate::app::prepare(crate::app::config::AppPlatform::Android);
        crate::app::bridge::start_shared();
        let pref = shell::requested().unwrap_or_else(|| services().initial_prefs.theme);
        shell::launch_parts(pref)
    }

    /// `MainActivity.emberPowerSave(on)`: the device started or stopped saving power
    /// (`PowerManager.isPowerSaveMode`, #229). JNI `jboolean` is one byte.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_dioxus_main_MainActivity_emberPowerSave(
        _env: *mut std::ffi::c_void,
        _this: *mut std::ffi::c_void,
        on: u8,
    ) {
        if let Some(s) = crate::app::services::try_services() {
            s.client.set_device_saves_power(on != 0);
        }
    }

    /// `MainActivity.emberLifecycle(background, powerSave)`: the Activity stopped or started,
    /// with the battery saver as it is then. JNI `jboolean` is one byte.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_dioxus_main_MainActivity_emberLifecycle(
        _env: *mut std::ffi::c_void,
        _this: *mut std::ffi::c_void,
        background: u8,
        power_save: u8,
    ) {
        if let Some(s) = crate::app::services::try_services() {
            super::apply_lifecycle(&s.client, background != 0, power_save != 0);
        }
    }
}

/// The entry the toolkit's `JNI_OnLoad` calls (what `compose_rust::android_application!`
/// declares), launching the shell's root as a composition that holds Dioxus trees, so an editor
/// can be opened in it. The toolkit's macro launches a plain composable root, so this crate
/// declares the entry itself. It carries no OS condition (unit code has none): off Android it is
/// an exported function nothing calls, and the toolkit declares no symbol of that name there.
#[unsafe(no_mangle)]
pub extern "C" fn compose_rust_android_main() {
    let (builder, root) = entry::builder();
    let _ = builder
        .with_mode(compose_rust::LoopMode::Platform)
        .try_launch_runtime(dioxus_compose::composition_runtime(root));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l36_android_files_dir_is_the_data_dir_and_the_server_url_resolves_as_on_desktop() {
        let c = config_for("/data/user/0/dev.darkpyonix.ember/files", None);
        assert_eq!(c.server_url, crate::app::config::DEFAULT_SERVER_URL);
        assert_eq!(c.prefs_path(), Some(PathBuf::from("/data/user/0/dev.darkpyonix.ember/files/prefs.json")));
        assert_eq!(
            c.cache_path(),
            Some(PathBuf::from("/data/user/0/dev.darkpyonix.ember/files/client-cache.json"))
        );
        let c = config_for("/f", Some(" http://mini.local:8740/ ".into()));
        assert_eq!(c.server_url, "http://mini.local:8740");
        // The same resolution the desktop does from EMBER_DATA_DIR and EMBER_SERVER_URL.
        assert_eq!(
            c,
            AppConfig::from_values(Some("http://mini.local:8740".into()), Some(PathBuf::from("/f")), None)
        );
    }

    /// #229: the Activity reports Android's battery saver at start and on every change, and
    /// stops listening when it goes.
    #[test]
    fn the_activity_reports_the_battery_saver() {
        let activity = include_str!("../../android/MainActivity.kt");
        assert!(activity.contains("private external fun emberPowerSave(on: Boolean)"));
        assert!(activity.contains("PowerManager.ACTION_POWER_SAVE_MODE_CHANGED"));
        assert!(activity.contains("emberPowerSave(power.isPowerSaveMode)"));
        assert!(activity.contains("unregisterReceiver(powerSaveReceiver)"));
    }

    #[test]
    fn fr_n5_power_state_for_maps_background_and_power_save() {
        assert_eq!(power_state_for(false, false), PowerState::Foreground);
        assert_eq!(power_state_for(true, false), PowerState::Background);
        assert_eq!(power_state_for(false, true), PowerState::PowerSave);
        assert_eq!(power_state_for(true, true), PowerState::PowerSave);
    }

    /// The Activity reports going to the background on stop and coming back on start, with the
    /// battery saver read at that moment.
    #[test]
    fn fr_l36_the_activity_wires_lifecycle_and_power_save_to_native() {
        let activity = include_str!("../../android/MainActivity.kt");
        let declared = "private external fun emberLifecycle(background: Boolean, powerSave: Boolean)";
        assert!(activity.contains(declared));
        assert!(activity.contains("emberLifecycle(background, power.isPowerSaveMode)"));
        let start = activity.find("override fun onStart()").expect("onStart");
        let stop = activity.find("override fun onStop()").expect("onStop");
        let on_start = &activity[start..stop];
        let on_stop = &activity[stop..];
        assert!(on_start.contains("reportLifecycle(false)"), "onStart reports the foreground");
        assert!(on_stop.contains("reportLifecycle(true)"), "onStop reports the background");
    }

    /// The Activity's stop pauses push in the background and its start resumes it, while the
    /// battery saver reported with either keeps the transport in power save.
    #[tokio::test]
    async fn fr_l36_apply_lifecycle_pauses_and_resumes_with_the_power_save_flag() {
        use crate::core::api::Api;
        use crate::core::client::ClientConfig;
        let api = Api::new("http://127.0.0.1:9").unwrap();
        let client = Client::with_api(ClientConfig::new("http://127.0.0.1:9"), api).await;
        apply_lifecycle(&client, true, false);
        assert_eq!(client.power(), Power { background: true, device_saves_power: false });
        assert_eq!(client.power().state(), PowerState::Background);
        apply_lifecycle(&client, false, true);
        assert_eq!(client.power(), Power { background: false, device_saves_power: true });
        assert_eq!(client.power().state(), power_state_for(false, true));
        apply_lifecycle(&client, false, false);
        assert_eq!(client.power().state(), PowerState::Foreground);
    }

    #[test]
    fn fr_l36_the_activity_passes_exactly_the_listed_intent_settings() {
        let activity = include_str!("../../android/MainActivity.kt");
        for name in INTENT_SETTINGS {
            assert!(activity.contains(&format!("\"{name}\"")), "{name} is missing from MainActivity.kt");
        }
        assert!(activity.contains("\"EMBER_DATA_DIR\""));
        assert!(activity.contains("FLAG_DEBUGGABLE"), "intent settings are for debuggable builds only");
    }
}
