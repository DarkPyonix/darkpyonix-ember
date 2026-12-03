//! Starting the app at login (SPEC `FR-P8` (4b), #1259): the 설정 switch 로그인할 때 Ember 시작,
//! on by default (`Prefs::start_at_login`). The OS entry (a LaunchAgent, the registry's `Run`
//! value, an XDG autostart file) is `ember_platform::login_item`'s; this module decides what to
//! do with it, at each start of the desktop shell and when the switch changes.
//!
//! Only a build the installer installed touches the entry: a build run from a checkout
//! (`cargo run`, a test) neither starts itself at login nor removes the entry of the installed
//! app.
//!
//! Uninstalling removes the entry, with no leftover: Velopack's uninstall hook (Windows) runs
//! [`on_uninstall`]. A macOS or Linux app is removed by deleting it, with no hook; its entry
//! removes itself at the next login (`ember_platform::login_item::login_check`).

use std::io;
use std::path::{Path, PathBuf};

use ember_platform::login_item;
use ember_platform::os::Os;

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

/// What the uninstall hook does on `os`, for the login entry found under `home` and
/// `config_home` (`login_item::homes`): removes it, whatever the switch says. It needs no
/// window, server or network, because Velopack runs it in a process of its own and then exits.
/// Nothing there is no error (the switch was off).
pub fn uninstall(os: Os, home: &Path, config_home: Option<&Path>) -> io::Result<()> {
    login_item::remove_in(os, home, config_home, login_item::ID)
}

/// Velopack's uninstall hook (`--veloapp-uninstall`, Windows; FR-P8 (4b)), registered by
/// [`crate::app::self_update::startup`]: [`uninstall`] for this user. The process exits after
/// it, before any log is set up, so a failure has nowhere to go and is dropped.
pub fn on_uninstall() {
    let _ = login_item::homes().and_then(|(home, config)| uninstall(ember_platform::os::current(), &home, config.as_deref()));
}

/// Brings the login entry in line with `start_at_login`, on the runtime's blocking pool. Called
/// at the start of the desktop shell (after the update check started) and when the switch
/// changes.
pub fn apply(start_at_login: bool) {
    let Some(s) = crate::app::services::try_services() else { return };
    let platform = s.config.platform;
    s.rt.spawn_blocking(move || {
        let installed = installed_build();
        let action = login_action(start_at_login, platform, installed, installed && login_item::is_installed());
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
                login_item::install(&app_path(&exe, appimage.as_deref()), &[])
            }
            LoginAction::Remove => login_item::remove(),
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

    /// SPEC FR-P8 (4b): the uninstall hook removes the login entry the app installed, for a
    /// temporary home, and an uninstall with no entry (the switch was off) is no error. macOS
    /// and Linux run on any OS; Windows' `Run` value is `login_item`'s own test.
    #[test]
    fn fr_p8_login_uninstall_removes_the_entry() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&root).unwrap();
        for os in [Os::MacOs, Os::Linux] {
            let home = tempfile::tempdir_in(&root).unwrap();
            let item = login_item::LoginItem::app(Path::new("/opt/Ember/ember-app"), &[]);
            login_item::install_in(os, home.path(), None, &item).unwrap();
            assert!(login_item::is_installed_in(os, home.path(), None, login_item::ID), "{os:?}");
            uninstall(os, home.path(), None).unwrap();
            assert!(!login_item::is_installed_in(os, home.path(), None, login_item::ID), "{os:?}: no leftover");
            let dir = login_item::entry_path(os, home.path(), None, login_item::ID).unwrap();
            let left: Vec<_> = std::fs::read_dir(dir.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
            assert!(left.is_empty(), "{os:?}: {left:?}");
            uninstall(os, home.path(), None).unwrap();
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
