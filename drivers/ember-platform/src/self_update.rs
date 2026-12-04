//! Installing and updating the desktop app (feature `self-update`, SPEC `NFR-R2`, `FR-D3`)
//! through Velopack's `UpdateManager` (velopack 1.2.161). Its calls are blocking (ureq); a
//! caller runs them off the UI thread. Android and iOS are not installed by Velopack:
//! [`startup`] does nothing there and [`Installer::open`] answers [`NOT_ON_THIS_PLATFORM`].

use std::path::PathBuf;

/// Why [`Installer::open`] fails on Android and iOS.
pub const NOT_ON_THIS_PLATFORM: &str = "the app is not installed by Velopack on this platform";

/// Where releases are published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// An HTTP feed (GitHub Releases).
    Url(String),
    /// A local folder of packages (tests and side-loading).
    Dir(PathBuf),
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// Nothing newer (or an empty feed); the installed version.
    UpToDate(String),
    /// A newer release to download.
    Available(String),
    /// A newer release already downloaded (an earlier run), waiting to be applied.
    Pending(String),
}

/// Velopack's startup hook (NFR-R2 (1)): the first thing a desktop `main` runs. On an
/// install, update or uninstall hook it exits the process; otherwise it returns at once, also
/// for a build Velopack did not install. Nothing on Android and iOS.
///
/// `before_uninstall` runs when Velopack's uninstaller starts the app with its uninstall hook
/// (`--veloapp-uninstall`), before the process exits; it must not need a window, the server or
/// the network, and Velopack stops it after 30 seconds. Velopack has that hook on Windows only:
/// a macOS or Linux app is removed by deleting it, and nothing runs (FR-P8 (4b)).
pub fn startup(before_uninstall: fn()) {
    backend::startup(before_uninstall);
}

/// The installed app's updater. It remembers what the last [`Installer::check`] found for
/// [`Installer::download`], and the downloaded release for [`Installer::apply_and_restart`].
pub struct Installer {
    inner: backend::Inner,
}

impl Installer {
    /// `Err` with Velopack's words when the app is not installed by Velopack or the manager
    /// cannot start, and [`NOT_ON_THIS_PLATFORM`] on Android and iOS.
    pub fn open(source: &Source) -> Result<Self, String> {
        backend::Inner::open(source).map(|inner| Installer { inner })
    }

    /// Reads the feed, or finds a release an earlier run downloaded.
    pub fn check(&self) -> Result<Check, String> {
        self.inner.check()
    }

    /// Downloads the release the last [`Installer::check`] found.
    pub fn download(&self) -> Result<(), String> {
        self.inner.download()
    }

    /// Applies the downloaded release and restarts the app. Does not return on success.
    pub fn apply_and_restart(&self) -> Result<(), String> {
        self.inner.apply_and_restart()
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod backend {
    use std::sync::Mutex;

    use velopack::{sources, UpdateCheck, UpdateInfo, UpdateManager, VelopackAsset};

    use super::{Check, Source};

    pub fn startup(before_uninstall: fn()) {
        let app = velopack::VelopackApp::build().set_auto_apply_on_startup(false);
        #[cfg(windows)]
        let app = app.on_before_uninstall_fast_callback(move |_version| before_uninstall());
        #[cfg(not(windows))]
        let _ = before_uninstall;
        let mut app = app;
        app.run();
    }

    pub struct Inner {
        um: UpdateManager,
        /// What the last check found, for the download.
        found: Mutex<Option<UpdateInfo>>,
        /// The downloaded (or already pending) release, for the apply.
        ready: Mutex<Option<VelopackAsset>>,
    }

    impl Inner {
        pub fn open(source: &Source) -> Result<Self, String> {
            let um = match source {
                Source::Url(url) => UpdateManager::new(sources::HttpSource::new(url), None, None),
                Source::Dir(dir) => UpdateManager::new(sources::FileSource::new(dir), None, None),
            }
            .map_err(|e| e.to_string())?;
            Ok(Inner {
                um,
                found: Mutex::new(None),
                ready: Mutex::new(None),
            })
        }

        pub fn check(&self) -> Result<Check, String> {
            if let Some(asset) = self.um.get_update_pending_restart() {
                let v = asset.Version.clone();
                *self.ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(asset);
                return Ok(Check::Pending(v));
            }
            match self.um.check_for_updates().map_err(|e| e.to_string())? {
                UpdateCheck::RemoteIsEmpty | UpdateCheck::NoUpdateAvailable => {
                    Ok(Check::UpToDate(self.um.get_current_version_as_string()))
                }
                UpdateCheck::UpdateAvailable(info) => {
                    let v = info.TargetFullRelease.Version.clone();
                    *self.found.lock().unwrap_or_else(|e| e.into_inner()) = Some(*info);
                    Ok(Check::Available(v))
                }
            }
        }

        pub fn download(&self) -> Result<(), String> {
            let info = self
                .found
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .ok_or_else(|| "내려받을 새 버전이 없습니다".to_string())?;
            self.um
                .download_updates(&info, None)
                .map_err(|e| e.to_string())?;
            *self.ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(info.TargetFullRelease);
            Ok(())
        }

        pub fn apply_and_restart(&self) -> Result<(), String> {
            let asset = self
                .ready
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| "적용할 새 버전이 없습니다".to_string())?;
            self.um
                .apply_updates_and_restart(&asset)
                .map_err(|e| e.to_string())
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod backend {
    use super::{Check, Source, NOT_ON_THIS_PLATFORM};

    pub fn startup(_before_uninstall: fn()) {}

    pub enum Inner {}

    impl Inner {
        pub fn open(_source: &Source) -> Result<Self, String> {
            Err(NOT_ON_THIS_PLATFORM.into())
        }

        pub fn check(&self) -> Result<Check, String> {
            match *self {}
        }

        pub fn download(&self) -> Result<(), String> {
            match *self {}
        }

        pub fn apply_and_restart(&self) -> Result<(), String> {
            match *self {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test binary is not installed by Velopack, so opening its updater fails on every OS
    /// (with Velopack's words on desktop, with [`NOT_ON_THIS_PLATFORM`] on mobile).
    #[test]
    fn nfr_r2_an_uninstalled_build_has_no_installer() {
        let dir = tempfile::tempdir().unwrap();
        let err = Installer::open(&Source::Dir(dir.path().to_path_buf()))
            .err()
            .expect("not installed");
        assert!(!err.is_empty());
        if crate::os::current().is_mobile() {
            assert_eq!(err, NOT_ON_THIS_PLATFORM);
        }
    }
}
