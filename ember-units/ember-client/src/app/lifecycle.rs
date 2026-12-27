//! Whether the app is in the background and whether the device saves power, as the toolkit
//! reports them, turned into what the client core does with push (FR-L36, #1077).
//!
//! The renderer reports both on every platform that has them: Android at the Activity's
//! `onStop` and `onStart` and its battery saver, iOS when the app enters the background and
//! comes back and its Low Power Mode. The shell's root reads them with compose-rust's
//! `use_app_lifecycle` and `use_power_mode`, so no platform has lifecycle or power code of
//! Ember's own. A desktop window never goes to the background, so there only the power mode
//! can change anything.

use std::cell::Cell;
use std::rc::Rc;

use compose_rust::runtime::{Composable, disposable_effect, on_dispose, remember};
use compose_rust::{AppLifecycle, PowerMode, use_app_lifecycle, use_power_mode};
use ember_network::transport::PowerState;

use crate::core::client::{Client, Power};

/// The transport's power state for an app in the background or not, with the device saving
/// power or not. Saving power wins: a device that saves power gets no keepalives even in the
/// foreground. Pure, for tests; the client keeps the same rule.
pub fn power_state_for(background: bool, power_save: bool) -> PowerState {
    Power { background, device_saves_power: power_save }.state()
}

/// The lifecycle and power mode the toolkit reports, as the two flags the client takes.
/// `PowerMode::Unknown` (nothing reported yet, or a platform without the setting) is not saving.
pub fn flags_of(lifecycle: AppLifecycle, power: PowerMode) -> (bool, bool) {
    (lifecycle == AppLifecycle::Background, power == PowerMode::Low)
}

/// The app went to the background or came back (`background`, with `was_background` what it was
/// before, `None` at the first report), with the device saving power or not. Saving power is
/// applied first, so the power state the transport gets is already the right one. Push pauses
/// in the background and resumes, catching up on what was missed, when the app comes back. The
/// first report of the foreground changes nothing about push: the app starts with push running,
/// and resuming then would only drop the paths it is opening.
pub fn apply_lifecycle(client: &Client, was_background: Option<bool>, background: bool, power_save: bool) {
    client.set_device_saves_power(power_save);
    if was_background == Some(background) {
        return;
    }
    if background {
        client.pause_push();
    } else if was_background.is_some() {
        client.resume_push();
    }
}

/// Reads the toolkit's lifecycle and power mode in the shell's root and applies each change to
/// the client core. Draws nothing.
#[allow(non_snake_case)]
#[Composable]
pub fn LifecycleEffects() {
    let (background, power_save) = flags_of(use_app_lifecycle(), use_power_mode());
    let last: Rc<Cell<Option<bool>>> = remember(|| Rc::new(Cell::new(None)));
    disposable_effect((background, power_save), move || {
        if let Some(s) = crate::app::services::try_services() {
            apply_lifecycle(&s.client, last.get(), background, power_save);
            last.set(Some(background));
        }
        on_dispose(|| {})
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_n5_power_state_for_maps_background_and_power_save() {
        assert_eq!(power_state_for(false, false), PowerState::Foreground);
        assert_eq!(power_state_for(true, false), PowerState::Background);
        assert_eq!(power_state_for(false, true), PowerState::PowerSave);
        assert_eq!(power_state_for(true, true), PowerState::PowerSave);
    }

    /// The toolkit's values map to the client's flags; an unknown power mode is not saving.
    #[test]
    fn fr_l36_toolkit_lifecycle_and_power_mode_map_to_the_client_flags() {
        assert_eq!(flags_of(AppLifecycle::Foreground, PowerMode::Unknown), (false, false));
        assert_eq!(flags_of(AppLifecycle::Foreground, PowerMode::Normal), (false, false));
        assert_eq!(flags_of(AppLifecycle::Background, PowerMode::Normal), (true, false));
        assert_eq!(flags_of(AppLifecycle::Foreground, PowerMode::Low), (false, true));
        assert_eq!(flags_of(AppLifecycle::Background, PowerMode::Low), (true, true));
    }

    /// Going to the background pauses push and coming back resumes it, while saving power,
    /// reported with either, keeps the transport in power save.
    #[tokio::test]
    async fn fr_l36_apply_lifecycle_pauses_and_resumes_with_the_power_save_flag() {
        use crate::core::api::Api;
        use crate::core::client::ClientConfig;
        let api = Api::new("http://127.0.0.1:9").unwrap();
        let client = Client::with_api(ClientConfig::new("http://127.0.0.1:9"), api).await;
        // The first report, in the foreground: nothing about push changes.
        apply_lifecycle(&client, None, false, false);
        assert_eq!(client.power(), Power { background: false, device_saves_power: false });
        apply_lifecycle(&client, Some(false), true, false);
        assert_eq!(client.power(), Power { background: true, device_saves_power: false });
        assert_eq!(client.power().state(), PowerState::Background);
        apply_lifecycle(&client, Some(true), false, true);
        assert_eq!(client.power(), Power { background: false, device_saves_power: true });
        assert_eq!(client.power().state(), power_state_for(false, true));
        // Only the power mode changed: the transport leaves power save, push stays running.
        apply_lifecycle(&client, Some(false), false, false);
        assert_eq!(client.power().state(), PowerState::Foreground);
    }
}
