//! Starting the app at login (SPEC `FR-P8` (4b), #1259): the 설정 switch 로그인할 때 Ember 시작,
//! on by default (`Prefs::start_at_login`). The OS entry (a LaunchAgent, the registry's `Run`
//! value, an XDG autostart file) is `ember_platform::login_item`'s; this module decides what to
//! do with it, at each start of the desktop shell and when the switch changes.
//!
//! Only a build the installer installed touches the entry: a build run from a checkout
//! (`cargo run`, a test) neither starts itself at login nor removes the entry of the installed
//! app.

use std::path::{Path, PathBuf};

use crate::app::config::AppPlatform;

/// What to do with the login entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginAction {
    /// Write the entry (again: an update or a move can change the app's path).
    Install,
    Remove,
    Nothing,
}

/// The action for the switch `start_at_login` on `platform`, for a build the installer
/// installed (`installed_build`), when the entry is there (`entry_installed`) or not.
pub fn login_action(start_at_login: bool, platform: AppPlatform, installed_build: bool, entry_installed: bool) -> LoginAction {
    if platform != AppPlatform::Desktop || !installed_build {
        return LoginAction::Nothing;
    }
    match (start_at_login, entry_installed) {
        (true, _) => LoginAction::Install,
        (false, true) => LoginAction::Remove,
        (false, false) => LoginAction::Nothing,
    }
}

/// The program the entry starts: the AppImage itself when the app runs from one (`APPIMAGE`,
/// Linux: the running binary is inside its temporary mount), else the running binary.
pub fn app_path(current_exe: &Path, appimage: Option<&Path>) -> PathBuf {
    appimage.filter(|p| p.is_absolute()).unwrap_or(current_exe).to_path_buf()
}

/// Whether this build was installed by the installer (Velopack, NFR-R2): the update check of
/// this process found its installation.
fn installed_build() -> bool {
    crate::app::self_update::current().is_some_and(|u| u.state() != crate::app::self_update::UpdateState::NotInstalled)
}

/// Brings the login entry in line with `start_at_login`, on the runtime's blocking pool. Called
/// at the start of the desktop shell (after the update check started) and when the switch
/// changes.
pub fn apply(start_at_login: bool) {
    let Some(s) = crate::app::services::try_services() else { return };
    let platform = s.config.platform;
    s.rt.spawn_blocking(move || {
        let installed = installed_build();
        let action = login_action(start_at_login, platform, installed, installed && ember_platform::login_item::is_installed());
        let result = match action {
            LoginAction::Nothing => return,
            LoginAction::Install => {
                let exe = match std::env::current_exe() {
                    Ok(exe) => exe,
                    Err(e) => {
                        tracing::warn!("the path of this program is unknown, so it is not started at login: {e}");
                        return;
                    }
                };
                let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
                ember_platform::login_item::install(&app_path(&exe, appimage.as_deref()), &[])
            }
            LoginAction::Remove => ember_platform::login_item::remove(),
        };
        match result {
            Ok(()) => tracing::info!(?action, "login entry updated"),
            Err(e) => tracing::warn!(?action, "could not update the login entry: {e}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC FR-P8 (4b): on, the entry is written at every start; off, an entry there is removed;
    /// a phone or a build the installer did not install never touches it.
    #[test]
    fn fr_p8_login_setting_on_and_off() {
        use AppPlatform::*;
        assert_eq!(login_action(true, Desktop, true, false), LoginAction::Install);
        assert_eq!(login_action(true, Desktop, true, true), LoginAction::Install, "written again: the app's path can change");
        assert_eq!(login_action(false, Desktop, true, true), LoginAction::Remove);
        assert_eq!(login_action(false, Desktop, true, false), LoginAction::Nothing);
        for (on, there) in [(true, false), (true, true), (false, true), (false, false)] {
            assert_eq!(login_action(on, Desktop, false, there), LoginAction::Nothing, "a build run from a checkout");
            assert_eq!(login_action(on, Android, true, there), LoginAction::Nothing);
            assert_eq!(login_action(on, Ios, true, there), LoginAction::Nothing);
        }
    }

    /// SPEC FR-P8 (4b): an AppImage starts itself, not the binary in its temporary mount.
    #[test]
    fn fr_p8_login_an_appimage_starts_the_image() {
        let exe = Path::new("/tmp/.mount_EmberX/usr/bin/ember-app");
        assert_eq!(app_path(exe, Some(Path::new("/home/me/Apps/Ember.AppImage"))), Path::new("/home/me/Apps/Ember.AppImage"));
        assert_eq!(app_path(exe, None), exe);
        assert_eq!(app_path(exe, Some(Path::new("Ember.AppImage"))), exe, "a relative APPIMAGE is not a path to start");
    }
}
