//! Installed web-screen apps (SPEC `FR-L41.2`, #1243): the 앱 list of 설정. Installing a web
//! screen writes its record and its OS app-list entry; removing it in the list removes both
//! (owner, 2026-12-04: "둘 다"). The files are `ember_platform::app_install`'s; this module
//! decides what to install (the id, the window binary, the snapshot) and words the outcome.
//!
//! Every OS entry starts `ember-web-window --app <id>`, the web screen window (`FR-L41.4`), found
//! beside this binary. While that binary is not there 열기 and the install buttons are disabled
//! with that reason and install refuses, so no OS entry names a missing program. A native app is a
//! program of its own, which the server builds ([`native_app`]), and needs no window.

use std::io;
use std::path::{Path, PathBuf};

use ember_platform::app_entry::{file_name_for, valid_id, AppMode, InstallRecord};
use ember_platform::app_install::{self, Icon, Place};
use ember_platform::home_screen::{self, HomeScreen};
use ember_platform::os::Os;

use crate::app::home_apps::{self, HomeList};
use crate::app::{app_icon, native_app};
use crate::web_window::cli::BIN_NAME;
use crate::core::api::{Api, WebScreen, WebSnapshotError, WebSource};
use hyper::body::Bytes;

/// The section of 설정.
pub const TITLE: &str = "앱";
pub const SUBTITLE: &str =
    "웹 화면을 앱으로 설치하면 OS 앱 목록과 이 목록에 함께 나타납니다. 여기서 제거하면 OS 앱 목록의 항목과 앱 파일도 지웁니다.";
pub const NO_APPS: &str = "설치한 앱이 없습니다.";
pub const LOADING: &str = "앱을 불러오는 중입니다";
pub const SCREENS_HEADING: &str = "설치할 수 있는 웹 화면";
pub const NO_SCREENS: &str = "설치할 수 있는 웹 화면이 없습니다.";
pub const SCREENS_LOADING: &str = "웹 화면을 불러오는 중입니다";
pub const OPEN: &str = "열기";
pub const REMOVE: &str = "제거";
pub const REMOVE_CONFIRM: &str = "제거하기";
pub const CANCEL: &str = "취소";
pub const INSTALLING: &str = "설치하는 중입니다";
pub const REMOVING: &str = "제거하는 중입니다";
/// Why a screen whose page needs its server has no offline install (`FR-L41` (3)).
pub const OFFLINE_NEEDS_SERVER: &str = "오프라인 페이지: 서버가 있어야 열리는 페이지라 설치할 수 없습니다.";
pub const NATIVE_NEEDS_SERVER: &str = "네이티브: 서버가 있어야 열리는 페이지라 설치할 수 없습니다.";
/// Why a mode is not offered while another app has the screen's title (`FR-L41.2`).
pub const NAME_TAKEN: &str = "같은 이름의 앱이 설치되어 있습니다. 그 앱을 제거하면 다시 설치할 수 있습니다.";
pub const WINDOW_MISSING: &str = "웹 화면 창(ember-web-window)이 이 Ember에 없어 앱을 열 수 없습니다.";

/// The name of a build mode, as the 앱으로 설치 sheet of the mockup (`pwa.js`) words it.
pub fn mode_label(mode: AppMode) -> &'static str {
    match mode {
        AppMode::OnlinePage => "온라인 페이지",
        AppMode::OfflinePage => "오프라인 페이지",
        AppMode::Native => "네이티브 (dioxus-compose)",
    }
}

/// The button that installs a screen in `mode`.
pub fn install_label(mode: AppMode) -> String {
    format!("{}로 설치", mode_label(mode))
}

/// The confirmation line of removing `title`.
pub fn remove_question(title: &str) -> String {
    format!("{title} 앱을 제거합니다. OS 앱 목록의 항목과 앱 파일을 지웁니다.")
}

/// One build mode a screen offers: installable, or shown with the reason it is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    Install(AppMode),
    Unavailable(&'static str),
}

/// One screen of the install part: its id, its title and what it offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenRow {
    pub screen: String,
    pub title: String,
    pub offers: Vec<Offer>,
}

/// The modes a screen of `source` offers: the online page always; the offline page and the native
/// app for a conversation's files, and for a CLI's page the reason it has neither. A source kind this client
/// does not know offers nothing.
pub fn offers(source: &WebSource) -> Vec<Offer> {
    match source {
        WebSource::Files { .. } => {
            vec![Offer::Install(AppMode::OnlinePage), Offer::Install(AppMode::OfflinePage), Offer::Install(AppMode::Native)]
        }
        WebSource::Cli { .. } => vec![
            Offer::Install(AppMode::OnlinePage),
            Offer::Unavailable(OFFLINE_NEEDS_SERVER),
            Offer::Unavailable(NATIVE_NEEDS_SERVER),
        ],
        WebSource::Unknown => vec![],
    }
}

/// [`offers`] on `os`. Android has no native app yet (`FR-L41.3` (c)), so it is not named there.
fn offers_on(source: &WebSource, os: Os) -> Vec<Offer> {
    let mut all = offers(source);
    if os == Os::Android {
        all.retain(|o| !matches!(o, Offer::Install(AppMode::Native) | Offer::Unavailable(NATIVE_NEEDS_SERVER)));
    }
    all
}

/// Whether an app titled `title` cannot be installed on `os` because an installed one has the
/// name: macOS and Windows name the OS entry by the title and their file systems ignore case,
/// Linux names it by the app id.
fn name_taken(title: &str, installed: &[InstallRecord], os: Os) -> bool {
    let name = |title: &str| file_name_for(shown_title(title)).to_lowercase();
    matches!(os, Os::MacOs | Os::Windows) && installed.iter().any(|r| name(&r.title) == name(title))
}

/// The install part on `os`: every screen with a mode not installed yet for it, in the server's
/// order (newest first). Such a mode is shown with [`NAME_TAKEN`] while an app has the screen's
/// title. A screen whose every mode is installed leaves the part.
pub fn screen_rows(screens: &[WebScreen], installed: &[InstallRecord], os: Os) -> Vec<ScreenRow> {
    screens
        .iter()
        .filter_map(|s| {
            let taken = name_taken(&s.title, installed, os);
            let left: Vec<Offer> = offers_on(&s.source, os)
                .into_iter()
                .filter(|o| match o {
                    Offer::Install(m) => !installed.iter().any(|r| r.screen == s.id && r.mode == *m),
                    Offer::Unavailable(_) => true,
                })
                .collect();
            let installable = left.iter().any(|o| matches!(o, Offer::Install(_)));
            // One reason for the screen, however many modes it stops.
            let offers = if taken { vec![Offer::Unavailable(NAME_TAKEN)] } else { left };
            installable.then(|| ScreenRow { screen: s.id.clone(), title: shown_title(&s.title).to_string(), offers })
        })
        .collect()
}

/// A screen's title, or 웹 화면 when it has none.
pub fn shown_title(title: &str) -> &str {
    if title.trim().is_empty() { "웹 화면" } else { title }
}

/// A new app id from `title`: its ASCII letters and digits in lower case, other runs as one
/// `-`, at most 48 characters, `app` when nothing is left; `-2`, `-3`, ... when `taken`.
pub fn new_id(title: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let mut slug: String = slug.trim_matches('-').chars().take(48).collect();
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        slug = "app".into();
    }
    if !taken(&slug) {
        return slug;
    }
    (2u32..).map(|n| format!("{slug}-{n}")).find(|id| !taken(id)).expect("some suffix is free")
}

/// The apps folder: `apps` in the client's data folder (`<OS data>/ember/apps`, `FR-L41.2` (1)).
pub fn apps_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("apps")
}

/// Why an install, a removal or an open failed.
#[derive(Debug)]
pub enum AppError {
    /// The client runs with no data folder (memory only).
    NoDataFolder,
    /// The app runs from an AppImage: the binaries beside it live in a mount that changes at
    /// every start, so an entry could not name the window.
    AppImage,
    /// The window binary is not beside this one.
    NoWindow,
    /// The screen's page needs its server (409 `needs_server`).
    NeedsServer,
    /// The server did not answer the screen or its snapshot.
    Server(String),
    /// The server did not build the native app; the line to show.
    Native(String),
    Io(io::Error),
}

/// The line the 앱 list shows for `e`.
pub fn error_text(e: &AppError) -> String {
    match e {
        AppError::NoDataFolder => "데이터 폴더 없이 실행 중이라 앱을 설치할 수 없습니다.".into(),
        AppError::AppImage => {
            "AppImage로 실행한 Ember에서는 앱을 설치할 수 없습니다. 앱이 시작할 창의 경로가 실행할 때마다 바뀝니다.".into()
        }
        AppError::NoWindow => WINDOW_MISSING.into(),
        AppError::NeedsServer => OFFLINE_NEEDS_SERVER.into(),
        AppError::Server(t) => format!("웹 화면을 받지 못했습니다: {t}"),
        AppError::Native(t) => t.clone(),
        AppError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            "같은 이름의 앱이 이미 설치되어 있습니다. 먼저 제거하세요.".into()
        }
        AppError::Io(e) => format!("앱 파일을 쓰거나 지우지 못했습니다: {e}"),
    }
}

/// The web screen window beside `current_exe`, or [`AppError::AppImage`] when the app runs from an
/// AppImage (`appimage`, the `APPIMAGE` variable).
pub fn web_window_path(current_exe: &Path, appimage: Option<&Path>) -> Result<PathBuf, AppError> {
    if appimage.is_some_and(Path::is_absolute) {
        return Err(AppError::AppImage);
    }
    Ok(current_exe.parent().unwrap_or(Path::new("")).join(BIN_NAME))
}

/// Whether the web screen window is installed beside this binary. While it is not, the 앱 list disables 열기 and every install button and says why, so no OS entry is written
/// that starts a missing program.
pub fn web_window_present() -> bool {
    this_web_window().is_ok_and(|p| p.is_file())
}

fn this_web_window() -> Result<PathBuf, AppError> {
    let exe = std::env::current_exe().map_err(AppError::Io)?;
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    web_window_path(&exe, appimage.as_deref())
}

fn data_dir() -> Result<PathBuf, AppError> {
    crate::app::services::try_services().and_then(|s| s.config.data_dir.clone()).ok_or(AppError::NoDataFolder)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T, AppError> {
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r.map_err(AppError::Io),
        Err(e) => Err(AppError::Io(io::Error::other(e.to_string()))),
    }
}

/// The installed apps of this client. No data folder is an empty list.
pub async fn list() -> Vec<InstallRecord> {
    let Ok(dir) = data_dir() else { return vec![] };
    blocking(move || Ok(app_install::list_apps(&apps_dir(&dir)))).await.unwrap_or_default()
}

/// What an app opens with: the web screen window, with the page's files for an offline page, or
/// its own program.
enum Content {
    Window(PathBuf, Option<Bytes>),
    Program(Bytes),
}

/// The web screen window. An OS entry must not start a missing program (`FR-L41.2` (2)).
fn present_window() -> Result<PathBuf, AppError> {
    let window = this_web_window()?;
    if window.is_file() { Ok(window) } else { Err(AppError::NoWindow) }
}

/// Installs `screen` in `mode` for this user: for the offline page, the server's snapshot is
/// fetched first, and for a native app the server builds it first. The app's icon is the page's,
/// else Ember's ([`app_icon`]). `page` names the captured page a native app is built from
/// ([`native_app::check_captured`]). Returns the apps afterwards.
pub async fn install(screen: WebScreen, mode: AppMode, page: Option<String>) -> Result<Vec<InstallRecord>, AppError> {
    let dir = data_dir()?;
    let api = crate::app::services::services().client.api();
    if let Some(home) = home_screen::current() {
        return install_on_phone(dir, &api, home, screen, mode).await;
    }
    // One install of a screen's native app at a time, until its files are written.
    let _building = match mode {
        AppMode::Native => Some(native_app::Building::of(&screen.id)?),
        AppMode::OnlinePage | AppMode::OfflinePage => None,
    };
    let content = match mode {
        AppMode::OnlinePage => Content::Window(present_window()?, None),
        AppMode::OfflinePage => {
            let window = present_window()?;
            Content::Window(window, Some(snapshot_of(&api, &screen.id).await?))
        }
        AppMode::Native => Content::Program(native_app::program(&api, &screen.id, page.as_deref(), native_app::POLL).await?),
    };
    let icon = app_icon::of_screen(&api, &screen.id).await;
    blocking(move || {
        let homes = app_install::current_homes()?;
        let place = Place::current(&homes);
        let icon = app_icon::for_os(icon, place.os)?;
        let apps = apps_dir(&dir);
        let id = new_id(&screen.title, |id| apps.join(id).exists());
        let rec = InstallRecord {
            id,
            screen: screen.id,
            mode,
            title: shown_title(&screen.title).to_string(),
            entry: match screen.source {
                WebSource::Files { entry, .. } if mode == AppMode::OfflinePage => Some(entry),
                _ => None,
            },
            icon: None,
            paths: vec![],
            port: None,
        };
        let icon = Some(Icon { name: icon.name, bytes: &icon.bytes });
        match &content {
            Content::Window(window, snapshot) => app_install::install_app(&apps, &place, window, rec, icon, snapshot.as_deref())?,
            Content::Program(program) => app_install::install_program(&apps, &place, program, rec, icon)?,
        };
        Ok(app_install::list_apps(&apps))
    })
    .await
}

/// [`install`] on a phone (`FR-L41.6` (5)), which offers no native app.
async fn install_on_phone(
    dir: PathBuf,
    api: &Api,
    home: &'static dyn HomeScreen,
    screen: WebScreen,
    mode: AppMode,
) -> Result<Vec<InstallRecord>, AppError> {
    let snapshot = match mode {
        AppMode::OfflinePage => Some(snapshot_of(api, &screen.id).await?),
        AppMode::OnlinePage | AppMode::Native => None,
    };
    let icon = app_icon::of_screen(api, &screen.id).await;
    blocking(move || {
        let icon = app_icon::for_os(icon, Os::Android)?;
        let apps = apps_dir(&dir);
        home_apps::install(&apps, home, &screen, mode, Some(Icon { name: icon.name, bytes: &icon.bytes }), snapshot.as_deref())?;
        Ok(app_install::list_apps(&apps))
    })
    .await
}

/// The files of a screen's page, for an offline app.
async fn snapshot_of(api: &Api, screen: &str) -> Result<Bytes, AppError> {
    api.web_snapshot(screen).await.map_err(|e| match e {
        WebSnapshotError::NeedsServer => AppError::NeedsServer,
        WebSnapshotError::Api(e) => AppError::Server(e.to_string()),
    })
}

/// Removes the app `id`: its OS entry and its folder. Returns the apps afterwards.
pub async fn remove(id: String) -> Result<Vec<InstallRecord>, AppError> {
    let dir = data_dir()?;
    blocking(move || {
        let apps = apps_dir(&dir);
        if let Some(home) = home_screen::current() {
            home_apps::remove(&apps, home, &id)?;
            return Ok(app_install::list_apps(&apps));
        }
        let homes = app_install::current_homes()?;
        app_install::uninstall_app(&apps, &Place::current(&homes), &id)?;
        Ok(app_install::list_apps(&apps))
    })
    .await
}

/// What the home screen holds; `None` on a computer, and when the system does not say.
pub async fn home_list() -> Option<HomeList> {
    let home = home_screen::current()?;
    blocking(move || HomeList::read(home)).await.inspect_err(|e| tracing::warn!("the home screen cannot be read: {e:?}")).ok()
}

/// Has the launcher ask for the shortcut of `app` again (홈 화면에 추가).
pub async fn add_to_home(app: InstallRecord) -> Result<(), AppError> {
    let Some(home) = home_screen::current() else { return Ok(()) };
    let dir = data_dir()?;
    blocking(move || home_apps::add(&apps_dir(&dir), home, &app)).await
}

/// Opens the app `rec`, as its OS entry does: a native app's own program, else the web screen
/// window.
pub fn open(rec: &InstallRecord) -> Result<(), AppError> {
    if !valid_id(&rec.id) {
        return Err(AppError::Io(io::Error::new(io::ErrorKind::InvalidInput, "not an app id")));
    }
    let program = match rec.mode {
        AppMode::OnlinePage | AppMode::OfflinePage => present_window()?,
        AppMode::Native => app_install::program_path_in(&apps_dir(&data_dir()?), ember_platform::os::current(), &rec.id),
    };
    let mut child = std::process::Command::new(program)
        .args(rec.args())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(AppError::Io)?;
    // Reaped on a thread of its own, so no zombie is left while the app runs.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(id: &str, title: &str, source: WebSource) -> WebScreen {
        WebScreen { id: id.into(), title: title.into(), source, session: None, created_at: 0 }
    }

    fn files() -> WebSource {
        WebSource::Files { computer: "c".into(), root: "/w".into(), entry: "index.html".into() }
    }

    fn installed(screen: &str, mode: AppMode) -> InstallRecord {
        InstallRecord { id: "x".into(), screen: screen.into(), mode, title: "X".into(), entry: None, icon: None, paths: vec![], port: None }
    }

    /// SPEC FR-L41 (3), FR-L41.2: a conversation's page offers the three modes; a
    /// CLI's page offers the online page and says why it has no other; an unknown source offers
    /// nothing.
    #[test]
    fn fr_l41_2_offers_per_source() {
        assert_eq!(
            offers(&files()),
            [AppMode::OnlinePage, AppMode::OfflinePage, AppMode::Native].map(Offer::Install).to_vec()
        );
        assert_eq!(
            offers(&WebSource::Cli { cli: "t".into() }),
            vec![
                Offer::Install(AppMode::OnlinePage),
                Offer::Unavailable(OFFLINE_NEEDS_SERVER),
                Offer::Unavailable(NATIVE_NEEDS_SERVER)
            ]
        );
        assert!(offers(&WebSource::Unknown).is_empty());
        assert_eq!(install_label(AppMode::OnlinePage), "온라인 페이지로 설치");
        assert_eq!(install_label(AppMode::OfflinePage), "오프라인 페이지로 설치");
    }

    /// SPEC FR-L41.2: a mode already installed for a screen is not offered again, and a screen
    /// with nothing left to install leaves the list.
    #[test]
    fn fr_l41_2_screen_rows_skip_installed_modes() {
        let screens = vec![
            screen("s1", "Board", files()),
            screen("s2", "", WebSource::Cli { cli: "t".into() }),
            screen("s3", "Later", WebSource::Unknown),
        ];
        let rows = screen_rows(&screens, &[installed("s1", AppMode::OnlinePage)], Os::Linux);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], ScreenRow { screen: "s1".into(), title: "Board".into(), offers: vec![Offer::Install(AppMode::OfflinePage), Offer::Install(AppMode::Native)] });
        assert_eq!(rows[1].title, "웹 화면");
        let rows = screen_rows(&screens, &[installed("s1", AppMode::OnlinePage), installed("s1", AppMode::OfflinePage), installed("s1", AppMode::Native), installed("s2", AppMode::OnlinePage)], Os::Linux);
        assert!(rows.is_empty(), "{rows:?}");
    }

    /// SPEC FR-L41.6, FR-L41.3: a phone offers a conversation's page online and offline, and a CLI's
    /// page online with the reason it has no offline page.
    #[test]
    fn fr_l41_6_a_clis_page_has_no_offline_mode() {
        let screens = [screen("s1", "Board", files()), screen("s2", "Tool", WebSource::Cli { cli: "t".into() })];
        let rows = screen_rows(&screens, &[], Os::Android);
        assert_eq!(rows[0].offers, [Offer::Install(AppMode::OnlinePage), Offer::Install(AppMode::OfflinePage)]);
        assert_eq!(rows[1].offers, [Offer::Install(AppMode::OnlinePage), Offer::Unavailable(OFFLINE_NEEDS_SERVER)]);
    }

    /// SPEC FR-L41.2 (#1549): where the OS entry is named by the title, a screen whose title an
    /// installed app has says so instead of offering an install that is refused.
    #[test]
    fn fr_l41_2_a_taken_name_is_not_offered() {
        let screens = vec![screen("s1", "Board", files()), screen("s2", "board", files()), screen("s3", "Other", files())];
        let have = [InstallRecord { title: "Board".into(), ..installed("s1", AppMode::OnlinePage) }];
        for os in [Os::MacOs, Os::Windows] {
            let rows = screen_rows(&screens, &have, os);
            assert_eq!(rows[0].offers, vec![Offer::Unavailable(NAME_TAKEN)], "{os:?}: its other mode");
            assert_eq!(rows[1].offers, vec![Offer::Unavailable(NAME_TAKEN)], "{os:?}: another screen, the same name");
            assert_eq!(rows[2].offers, offers(&files()), "{os:?}");
        }
        let rows = screen_rows(&screens, &have, Os::Linux);
        assert_eq!(rows[0].offers, vec![Offer::Install(AppMode::OfflinePage), Offer::Install(AppMode::Native)]);
        assert_eq!(rows[1].offers, offers(&files()));
    }

    /// SPEC FR-L41.2 (1): ids are `[a-z0-9-]`, at most 64, and never taken twice.
    #[test]
    fn fr_l41_2_new_ids_are_valid_and_free() {
        assert_eq!(new_id("Sales Board (Q4)!", |_| false), "sales-board-q4");
        assert_eq!(new_id("주간 사용량", |_| false), "app");
        assert_eq!(new_id("--A--", |_| false), "a");
        let taken = ["board", "board-2"];
        assert_eq!(new_id("Board", |id| taken.contains(&id)), "board-3");
        let long = new_id(&"ab ".repeat(40), |id| !id.ends_with("-9"));
        assert!(valid_id(&long), "{long}");
        for t in ["x", "", "a b", &"z".repeat(200), "-", "A-"] {
            let id = new_id(t, |_| false);
            assert!(valid_id(&id), "{t:?} -> {id}");
        }
    }

    /// SPEC FR-L41 (2), FR-L41.2 (2): the entry and 열기 start the window beside this binary; an
    /// AppImage cannot name it.
    #[test]
    fn fr_l41_2_the_window_is_beside_the_app() {
        let exe = Path::new("/opt/Ember/ember-app");
        assert_eq!(web_window_path(exe, None).unwrap(), Path::new("/opt/Ember").join(BIN_NAME));
        assert!(matches!(web_window_path(exe, Some(Path::new("/home/u/Ember.AppImage"))), Err(AppError::AppImage)));
        assert!(web_window_path(exe, Some(Path::new("rel.AppImage"))).is_ok(), "a relative APPIMAGE is not an AppImage run");
    }

    /// SPEC FR-L41.2: the list words a taken entry and a missing window.
    #[test]
    fn fr_l41_2_error_lines() {
        let taken = AppError::Io(io::Error::new(io::ErrorKind::AlreadyExists, "x"));
        assert_eq!(error_text(&taken), "같은 이름의 앱이 이미 설치되어 있습니다. 먼저 제거하세요.");
        assert_eq!(error_text(&AppError::NoWindow), WINDOW_MISSING);
        assert_eq!(error_text(&AppError::NeedsServer), OFFLINE_NEEDS_SERVER);
    }
}
