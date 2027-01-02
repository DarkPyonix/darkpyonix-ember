//! Installed web-screen apps on a phone (SPEC `FR-L41.6` (5) to (7), #1243): the shortcut on the
//! home screen, what a tap on it opens, and removal. The files are `ember_platform::app_install`'s
//! and the system's calls `ember_platform::home_screen`'s; this module decides and words them.
//!
//! The launcher does not say whether the user took a shortcut, so nothing here keeps it: what the
//! 앱 list shows is read from the home screen each time ([`on_home_screen`]).

use std::collections::HashSet;
use std::io;
use std::path::Path;

use ember_platform::app_entry::{valid_id, AppMode, InstallRecord};
use ember_platform::app_install::{app_dir_in, install_on_phone, uninstall_on_phone, Icon};
use ember_platform::home_screen::{HomeScreen, Shortcut};

use crate::app::installed_apps::{new_id, shown_title};
use crate::core::api::{WebScreen, WebSource};

/// The scheme of a shortcut's address, `ember-app://<app id>`.
pub const SCHEME: &str = "ember-app";
const ACTION_VIEW: &str = "android.intent.action.VIEW";
/// The application's id (`Dioxus.toml`).
const PACKAGE: &str = "dev.darkpyonix.ember";
/// Ember's Activity (`android/MainActivity.kt`).
const ACTIVITY: &str = "dev.dioxus.main.MainActivity";

pub const NOT_ON_HOME: &str = "홈 화면에 없음";
pub const ADD_TO_HOME: &str = "홈 화면에 추가";
/// Shown when the launcher takes no shortcut.
pub const CANNOT_PIN: &str = "이 홈 화면에는 바로가기를 추가할 수 없습니다. 앱은 이 목록에서 엽니다.";
/// The line of the 앱 list after a tap on the shortcut of an app that is not there.
pub const NOT_INSTALLED: &str = "이 앱은 더 이상 설치되어 있지 않습니다.";
/// What the launcher shows on a tap after the removal.
pub const REMOVED: &str = "Ember에서 제거한 앱입니다.";

/// The shortcut of the installed `app`.
pub fn shortcut(apps: &Path, app: &InstallRecord) -> Shortcut {
    Shortcut {
        id: app.id.clone(),
        label: app.title.clone(),
        icon: app.icon.as_ref().map(|name| app_dir_in(apps, &app.id).join(name)),
        action: ACTION_VIEW,
        package: PACKAGE,
        class: ACTIVITY,
        data: format!("{SCHEME}://{}", app.id),
    }
}

/// What an address the system opens Ember with asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tap<'a> {
    Open(&'a InstallRecord),
    /// An app that is not installed: the 앱 list with [`NOT_INSTALLED`].
    NotInstalled,
    /// Not an app's address.
    Other,
}

pub fn tap<'a>(address: &str, installed: &'a [InstallRecord]) -> Tap<'a> {
    match address.split_once("://") {
        Some((scheme, id)) if scheme.eq_ignore_ascii_case(SCHEME) && valid_id(id) => {
            installed.iter().find(|app| app.id == id).map_or(Tap::NotInstalled, Tap::Open)
        }
        _ => Tap::Other,
    }
}

/// An app's place on the home screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnHome {
    Yes,
    /// [`NOT_ON_HOME`] with the button [`ADD_TO_HOME`].
    No,
    /// [`CANNOT_PIN`].
    CannotPin,
}

/// The place of the app `id`, as the home screen says now.
pub fn on_home_screen(home: &dyn HomeScreen, id: &str) -> io::Result<OnHome> {
    Ok(if home.held()?.iter().any(|held| held == id) {
        OnHome::Yes
    } else if home.can_pin() {
        OnHome::No
    } else {
        OnHome::CannotPin
    })
}

/// Installs `screen` in `mode`: the files and the record first, then the launcher asks the user for
/// the shortcut. The app is installed whatever the launcher does, and opens from the 앱 list.
pub fn install(
    apps: &Path,
    home: &dyn HomeScreen,
    screen: &WebScreen,
    mode: AppMode,
    icon: Option<Icon<'_>>,
    snapshot: Option<&[u8]>,
) -> io::Result<InstallRecord> {
    // A shortcut of an app that was removed stays on the home screen, turned off for good.
    let held: HashSet<String> = home.held()?.into_iter().collect();
    let rec = InstallRecord {
        id: new_id(&screen.title, |id| held.contains(id) || app_dir_in(apps, id).exists()),
        screen: screen.id.clone(),
        mode,
        title: shown_title(&screen.title).to_owned(),
        entry: match &screen.source {
            WebSource::Files { entry, .. } if mode == AppMode::OfflinePage => Some(entry.clone()),
            _ => None,
        },
        icon: None,
        paths: vec![],
        port: None,
    };
    let rec = install_on_phone(apps, rec, icon, snapshot)?;
    if let Err(e) = add(apps, home, &rec) {
        tracing::warn!("the launcher was not asked for the shortcut of {}: {e}", rec.id);
    }
    Ok(rec)
}

/// Has the launcher ask the user for the shortcut of `app`, when it takes one ([`ADD_TO_HOME`]).
pub fn add(apps: &Path, home: &dyn HomeScreen, app: &InstallRecord) -> io::Result<()> {
    if home.can_pin() { home.pin(&shortcut(apps, app)) } else { Ok(()) }
}

/// Removes the app `id`: its files, then its shortcut is turned off with [`REMOVED`]. An app cannot
/// take a shortcut off the home screen. When the system does not turn it off, a tap still finds no
/// app ([`Tap::NotInstalled`]).
pub fn remove(apps: &Path, home: &dyn HomeScreen, id: &str) -> io::Result<()> {
    uninstall_on_phone(apps, id)?;
    let held = home.held().is_ok_and(|held| held.iter().any(|h| h == id));
    if held && let Err(e) = home.disable(id, REMOVED) {
        tracing::warn!("the shortcut of the removed app {id} stays on: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_platform::app_install::list_apps;
    use std::cell::{Cell, RefCell};

    /// A home screen whose user takes every shortcut, or none.
    #[derive(Default)]
    struct Phone {
        refuses: Cell<bool>,
        old: bool,
        asked: RefCell<Vec<Shortcut>>,
        held: RefCell<Vec<String>>,
        off: RefCell<Vec<(String, String)>>,
    }

    impl HomeScreen for Phone {
        fn can_pin(&self) -> bool {
            !self.old
        }
        fn held(&self) -> io::Result<Vec<String>> {
            Ok(self.held.borrow().clone())
        }
        fn pin(&self, shortcut: &Shortcut) -> io::Result<()> {
            if self.off.borrow().iter().any(|(id, _)| *id == shortcut.id) {
                return Err(io::Error::other("a disabled id"));
            }
            self.asked.borrow_mut().push(shortcut.clone());
            if !self.refuses.get() {
                self.held.borrow_mut().push(shortcut.id.clone());
            }
            Ok(())
        }
        fn disable(&self, id: &str, message: &str) -> io::Result<()> {
            self.off.borrow_mut().push((id.to_owned(), message.to_owned()));
            Ok(())
        }
    }

    fn board() -> WebScreen {
        WebScreen { id: "s1".into(), title: "Board".into(), source: WebSource::Cli { cli: "t".into() }, session: None, created_at: 0 }
    }

    fn put(apps: &Path, phone: &Phone) -> InstallRecord {
        install(apps, phone, &board(), AppMode::OnlinePage, Some(Icon { name: "app.png", bytes: b"png" }), None).unwrap()
    }

    /// SPEC FR-L41.6 (5): the files come first, and the shortcut names Ember's own Activity, so no
    /// other app can answer the tap.
    #[test]
    fn fr_l41_6_the_shortcut_is_an_explicit_view_of_embers_activity() {
        let dir = tempfile::tempdir().unwrap();
        let phone = Phone::default();
        let app = put(dir.path(), &phone);
        assert_eq!(list_apps(dir.path()), std::slice::from_ref(&app));
        assert!(app.paths.is_empty());
        assert_eq!(
            *phone.asked.borrow(),
            [Shortcut {
                id: "board".into(),
                label: "Board".into(),
                icon: Some(dir.path().join("board").join("app.png")),
                action: "android.intent.action.VIEW",
                package: "dev.darkpyonix.ember",
                class: "dev.dioxus.main.MainActivity",
                data: "ember-app://board".into(),
            }]
        );
        assert!(include_str!("../../Dioxus.toml").contains(&format!("identifier = \"{PACKAGE}\"")));
        let (package, class) = ACTIVITY.rsplit_once('.').unwrap();
        let activity = include_str!("../../android/MainActivity.kt");
        assert!(activity.lines().any(|line| line == format!("package {package}")) && activity.contains(&format!("class {class} ")));
    }

    /// SPEC FR-L41.6 (6): a tap opens the installed app, and an id with no record says so.
    #[test]
    fn fr_l41_6_a_tap_opens_the_installed_app_and_an_unknown_id_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let apps = [put(dir.path(), &Phone::default())];
        assert_eq!(tap("ember-app://board", &apps), Tap::Open(&apps[0]));
        assert_eq!(tap("ember-app://gone", &apps), Tap::NotInstalled);
        for other in ["ember-app://../board", "ember-app://board/x", "ember-app://", "ember-web://board", "https://board", "board", ""] {
            assert_eq!(tap(other, &apps), Tap::Other, "{other}");
        }
    }

    /// SPEC FR-L41.6 (5): a refusal is not reported, so the home screen is read, and the app is
    /// offered again.
    #[test]
    fn fr_l41_6_an_app_without_a_shortcut_offers_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let phone = Phone::default();
        phone.refuses.set(true);
        let app = put(dir.path(), &phone);
        assert_eq!(on_home_screen(&phone, &app.id).unwrap(), OnHome::No);
        phone.refuses.set(false);
        add(dir.path(), &phone, &app).unwrap();
        assert_eq!(on_home_screen(&phone, &app.id).unwrap(), OnHome::Yes);

        let old = Phone { old: true, ..Phone::default() };
        let other = tempfile::tempdir().unwrap();
        let app = put(other.path(), &old);
        assert_eq!(on_home_screen(&old, &app.id).unwrap(), OnHome::CannotPin);
        assert!(old.asked.borrow().is_empty());
        assert_eq!(list_apps(other.path()), [app], "installed all the same");
    }

    /// SPEC FR-L41.6 (7): the files go, and the shortcut that stays says why.
    #[test]
    fn fr_l41_6_removal_deletes_the_files_and_disables_the_shortcut() {
        let dir = tempfile::tempdir().unwrap();
        let phone = Phone::default();
        let app = put(dir.path(), &phone);
        remove(dir.path(), &phone, &app.id).unwrap();
        assert!(!app_dir_in(dir.path(), &app.id).exists());
        assert_eq!(*phone.off.borrow(), [("board".to_owned(), REMOVED.to_owned())]);

        // An app whose shortcut the user never took has none to turn off.
        phone.refuses.set(true);
        let app = put(dir.path(), &phone);
        remove(dir.path(), &phone, &app.id).unwrap();
        assert_eq!(phone.off.borrow().len(), 1);
    }

    /// SPEC FR-L41.6 (7): the system never pins a disabled id again.
    #[test]
    fn fr_l41_6_a_new_app_takes_no_id_the_system_holds() {
        let dir = tempfile::tempdir().unwrap();
        let phone = Phone::default();
        let first = put(dir.path(), &phone);
        remove(dir.path(), &phone, &first.id).unwrap();
        let second = put(dir.path(), &phone);
        assert_eq!(second.id, "board-2");
        assert_eq!(on_home_screen(&phone, &second.id).unwrap(), OnHome::Yes);
    }
}
