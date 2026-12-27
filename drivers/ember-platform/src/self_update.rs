//! Installing and updating the desktop app (feature `self-update`, SPEC `NFR-R2`, `FR-D3`)
//! through Velopack's `UpdateManager` (velopack 1.2.161). Its calls are blocking (ureq); a
//! caller runs them off the UI thread. Android and iOS are not installed by Velopack:
//! [`startup`] does nothing there and [`Installer::open`] answers [`NOT_ON_THIS_PLATFORM`].

use std::path::{Path, PathBuf};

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

    /// Makes the downloaded release ready to replace the app. On macOS, when the app is on another
    /// disk than the package, it copies the package to a folder on the app's disk and answers that
    /// folder, which the caller removes with [`remove_copy`] once the update is over. Nothing else
    /// has changed when it fails.
    pub fn prepare(&self) -> Result<Option<PathBuf>, String> {
        self.inner.prepare()
    }

    /// Applies the release [`Installer::prepare`] made ready and restarts the app. Does not return
    /// on success.
    pub fn apply_and_restart(&self) -> Result<(), String> {
        self.inner.apply_and_restart()
    }
}

/// The name of the folder [`Installer::prepare`] copies a package to.
const COPY_FOLDER: &str = "ember-update";

/// Removes a folder [`Installer::prepare`] answered, and the empty folder the system made for it.
/// Any other path is left alone.
pub fn remove_copy(folder: &Path) {
    if folder.file_name() != Some(COPY_FOLDER.as_ref()) {
        return;
    }
    let _ = std::fs::remove_dir_all(folder);
    if let Some(parent) = folder.parent() {
        // Only when it is empty.
        let _ = std::fs::remove_dir(parent);
    }
}

/// A package beside an app on another disk than the package's (SPEC NFR-R2 (7)). Velopack's
/// updater on macOS renames the unpacked app into place, which works within one disk only.
#[cfg(any(test, target_os = "macos"))]
mod other_disk {
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{remove_copy, COPY_FOLDER};

    /// Copies `package` to a folder on the disk of `app` and answers that folder, or `None` when
    /// both are on one disk already. `device` names the disk of a path, and `folder` makes an
    /// empty folder on the disk of the app it is given.
    pub fn copy(
        app: &Path,
        package: &Path,
        device: impl Fn(&Path) -> io::Result<u64>,
        folder: impl FnOnce(&Path) -> Result<PathBuf, String>,
    ) -> Result<Option<PathBuf>, String> {
        let device = |p: &Path| device(p).map_err(|e| format!("{}: {e}", p.display()));
        let disk = device(app)?;
        if disk == device(package)? {
            return Ok(None);
        }
        let name = package.file_name().ok_or_else(|| format!("{} names no file", package.display()))?;
        let copy = folder(app)?.join(COPY_FOLDER);
        let copied = std::fs::create_dir(&copy).map_err(|e| format!("{}: {e}", copy.display())).and_then(|()| {
            if device(&copy)? != disk {
                return Err(format!("{} is not on the app's disk", copy.display()));
            }
            std::fs::copy(package, copy.join(name)).map_err(|e| format!("copying the package: {e}"))
        });
        match copied {
            Ok(_) => Ok(Some(copy)),
            Err(e) => {
                remove_copy(&copy);
                Err(e)
            }
        }
    }

    /// The disk a path is on.
    #[cfg(target_os = "macos")]
    pub fn device(path: &Path) -> io::Result<u64> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).map(|m| m.dev())
    }

    /// A new empty folder on the disk of `app`, from the system, which makes it for replacing an
    /// item there.
    #[cfg(target_os = "macos")]
    pub fn replacement_folder(app: &Path) -> Result<PathBuf, String> {
        use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL};
        let url = NSURL::from_file_path(app).ok_or_else(|| format!("{} is no file URL", app.display()))?;
        NSFileManager::defaultManager()
            .URLForDirectory_inDomain_appropriateForURL_create_error(
                NSSearchPathDirectory::ItemReplacementDirectory,
                NSSearchPathDomainMask::UserDomainMask,
                Some(&url),
                true,
            )
            .map_err(|e| e.localizedDescription().to_string())?
            .to_file_path()
            .ok_or_else(|| "the system's folder has no path".to_string())
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod backend {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use velopack::locator::VelopackLocatorConfig;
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
        /// The manager that works in the folder [`Inner::prepare`] copied the release to.
        elsewhere: Mutex<Option<UpdateManager>>,
        source: Source,
    }

    fn manager(source: &Source, paths: Option<VelopackLocatorConfig>) -> Result<UpdateManager, String> {
        match source {
            Source::Url(url) => UpdateManager::new(sources::HttpSource::new(url), None, paths),
            Source::Dir(dir) => UpdateManager::new(sources::FileSource::new(dir), None, paths),
        }
        .map_err(|e| e.to_string())
    }

    impl Inner {
        pub fn open(source: &Source) -> Result<Self, String> {
            Ok(Inner {
                um: manager(source, None)?,
                found: Mutex::new(None),
                ready: Mutex::new(None),
                elsewhere: Mutex::new(None),
                source: source.clone(),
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
            self.um.download_updates(&info, None).map_err(|e| e.to_string())?;
            *self.ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(info.TargetFullRelease);
            Ok(())
        }

        fn ready(&self) -> Result<VelopackAsset, String> {
            self.ready
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| "적용할 새 버전이 없습니다".to_string())
        }

        pub fn prepare(&self) -> Result<Option<PathBuf>, String> {
            let asset = self.ready()?;
            let (copy, um) = match self.beside_the_app(&asset)? {
                None => (None, None),
                Some(paths) => {
                    let copy = paths.PackagesDir.clone();
                    let um = manager(&self.source, Some(paths)).inspect_err(|_| super::remove_copy(&copy))?;
                    (Some(copy), Some(um))
                }
            };
            *self.elsewhere.lock().unwrap_or_else(|e| e.into_inner()) = um;
            Ok(copy)
        }

        /// Velopack's paths with the release copied to the app's disk, when it is on another one.
        #[cfg(target_os = "macos")]
        fn beside_the_app(&self, asset: &VelopackAsset) -> Result<Option<VelopackLocatorConfig>, String> {
            use super::other_disk;
            use velopack::locator::{auto_locate_app_manifest, LocationContext};
            let at = auto_locate_app_manifest(LocationContext::FromCurrentExe).map_err(|e| e.to_string())?;
            let app = at.get_root_dir();
            let package = at.get_packages_dir().join(&asset.FileName);
            let copy = other_disk::copy(&app, &package, other_disk::device, other_disk::replacement_folder)?;
            Ok(copy.map(|folder| VelopackLocatorConfig {
                // Velopack reads the manifest from either place.
                ManifestPath: [at.get_current_bin_dir(), app.join("Contents").join("Resources")]
                    .map(|d| d.join("sq.version"))
                    .into_iter()
                    .find(|p| p.exists())
                    .unwrap_or_default(),
                RootAppDir: app,
                UpdateExePath: at.get_update_path(),
                PackagesDir: folder,
                CurrentBinaryDir: at.get_current_bin_dir(),
                IsPortable: at.get_is_portable(),
            }))
        }

        /// Velopack's updater needs no copy here: it moves an AppImage across disks itself, and
        /// keeps the packages in the app's own folder on Windows.
        #[cfg(not(target_os = "macos"))]
        fn beside_the_app(&self, _asset: &VelopackAsset) -> Result<Option<VelopackLocatorConfig>, String> {
            Ok(None)
        }

        pub fn apply_and_restart(&self) -> Result<(), String> {
            let asset = self.ready()?;
            let elsewhere = self.elsewhere.lock().unwrap_or_else(|e| e.into_inner());
            elsewhere.as_ref().unwrap_or(&self.um).apply_updates_and_restart(&asset).map_err(|e| e.to_string())
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod backend {
    use std::path::PathBuf;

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

        pub fn prepare(&self) -> Result<Option<PathBuf>, String> {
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
        let err = Installer::open(&Source::Dir(dir.path().to_path_buf())).err().expect("not installed");
        assert!(!err.is_empty());
        if crate::os::current().is_mobile() {
            assert_eq!(err, NOT_ON_THIS_PLATFORM);
        }
    }

    /// An app and a package in two folders that stand for two disks: a path's disk is the first
    /// folder under the root.
    struct Disks {
        root: tempfile::TempDir,
        app: PathBuf,
        package: PathBuf,
    }

    impl Disks {
        fn new(app_disk: &str, package_disk: &str) -> Self {
            let root = tempfile::tempdir().unwrap();
            let app = root.path().join(app_disk).join("Ember.app");
            let package = root.path().join(package_disk).join("packages").join("ember-2-full.nupkg");
            std::fs::create_dir_all(&app).unwrap();
            std::fs::create_dir_all(package.parent().unwrap()).unwrap();
            std::fs::write(&package, b"new version").unwrap();
            Disks { root, app, package }
        }

        fn device(&self, path: &Path) -> std::io::Result<u64> {
            let inside = path.strip_prefix(self.root.path()).expect("a path of the test");
            Ok(match inside.components().next().and_then(|c| c.as_os_str().to_str()) {
                Some("one") => 1,
                _ => 2,
            })
        }

        /// What the system would make on `disk`.
        fn folder(&self, disk: &str) -> PathBuf {
            let folder = self.root.path().join(disk).join("system-made");
            std::fs::create_dir_all(&folder).unwrap();
            folder
        }
    }

    #[test]
    fn nfr_r2_an_update_on_the_disk_of_the_app_is_not_copied() {
        let d = Disks::new("one", "one");
        let copy = other_disk::copy(&d.app, &d.package, |p| d.device(p), |_| panic!("no folder is needed"));
        assert_eq!(copy, Ok(None));
    }

    #[test]
    fn nfr_r2_an_update_on_another_disk_is_copied_to_the_disk_of_the_app() {
        let d = Disks::new("one", "two");
        let made = d.folder("one");
        let copy = other_disk::copy(&d.app, &d.package, |p| d.device(p), |app| {
            assert_eq!(app, d.app);
            Ok(made.clone())
        })
        .unwrap()
        .expect("a copy");
        assert_eq!(d.device(&copy).unwrap(), d.device(&d.app).unwrap());
        assert_eq!(std::fs::read(copy.join("ember-2-full.nupkg")).unwrap(), b"new version");
        assert!(d.package.exists(), "the download stays for another try");

        remove_copy(&copy);
        assert!(!made.exists(), "the copy and the system's folder are gone");
    }

    #[test]
    fn nfr_r2_an_update_that_cannot_be_copied_leaves_nothing_behind() {
        let d = Disks::new("one", "two");
        let none = other_disk::copy(&d.app, &d.package, |p| d.device(p), |_| Err("read-only disk".into()));
        assert_eq!(none, Err("read-only disk".into()));

        let wrong = d.folder("two");
        assert!(other_disk::copy(&d.app, &d.package, |p| d.device(p), |_| Ok(wrong.clone())).is_err());
        assert!(!wrong.exists());

        // The package is a folder here, so copying it as a file fails.
        std::fs::remove_file(&d.package).unwrap();
        std::fs::create_dir(&d.package).unwrap();
        let made = d.folder("one");
        assert!(other_disk::copy(&d.app, &d.package, |p| d.device(p), |_| Ok(made.clone())).is_err());
        assert!(!made.exists());
    }

    #[test]
    fn nfr_r2_only_a_copy_of_ours_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("documents");
        std::fs::create_dir(&other).unwrap();
        remove_copy(&other);
        assert!(other.exists());

        // The folder around a copy stays while it holds something else.
        let ours = dir.path().join(COPY_FOLDER);
        std::fs::create_dir(&ours).unwrap();
        remove_copy(&ours);
        assert!(!ours.exists() && other.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn nfr_r2_macos_gives_a_folder_on_the_disk_of_the_app() {
        let app = tempfile::tempdir().unwrap();
        let folder = other_disk::replacement_folder(app.path()).unwrap();
        assert_eq!(other_disk::device(&folder).unwrap(), other_disk::device(app.path()).unwrap());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir(&folder).unwrap();
    }
}
