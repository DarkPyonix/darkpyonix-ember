//! Installed web-screen apps: the install record and the OS app-list entry (SPEC `FR-L41.2`).
//!
//! Everything here is pure, like the entry texts of `login_item` (`FR-P8` (4b)): it builds text
//! and paths from an [`InstallRecord`] and an [`Os`], and reads the record back with serde.
//! Writing, listing and removing the files is [`crate::app_install`]'s work, so every OS's layout
//! is testable on any OS.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::os::Os;

/// The build mode of an installed app (`FR-L41` (3)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppMode {
    /// The app loads the live screen through the server.
    #[serde(rename = "online")]
    OnlinePage,
    /// The app carries the screen's snapshot and needs no network.
    #[serde(rename = "offline")]
    OfflinePage,
    /// A dioxus-compose binary built by the fixed translator.
    #[serde(rename = "native")]
    Native,
}

impl AppMode {
    /// The name stored in the record.
    pub fn as_str(self) -> &'static str {
        match self {
            AppMode::OnlinePage => "online",
            AppMode::OfflinePage => "offline",
            AppMode::Native => "native",
        }
    }

    /// The mode a stored name names, or `None`.
    pub fn parse(s: &str) -> Option<AppMode> {
        match s {
            "online" => Some(AppMode::OnlinePage),
            "offline" => Some(AppMode::OfflinePage),
            "native" => Some(AppMode::Native),
            _ => None,
        }
    }
}

/// What the client stores for one installed app, in `<data dir>/ember/apps/<id>/app.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    /// `[a-z0-9-]`, 1 to 64 characters; also the folder name and the OS entry's file stem.
    pub id: String,
    /// The server's web screen id (`FR-S21`).
    pub screen: String,
    pub mode: AppMode,
    /// The name shown in the OS app list and in Ember's 앱 list.
    pub title: String,
    /// The page's file inside the snapshot of an offline app; `index.html` when there is none.
    #[serde(default)]
    pub entry: Option<String>,
    /// The icon file inside the app's folder, if the screen had one.
    #[serde(default)]
    pub icon: Option<String>,
    /// Every file or folder the install made outside the app's folder (the OS entry), removed
    /// on uninstall together with the app's folder.
    #[serde(default)]
    pub paths: Vec<String>,
    /// The loopback port a phone shows the app's page on (`FR-L41.6` (4)): the page's storage
    /// belongs to it. Computers have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// Why a record or an id is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEntryError {
    /// The id is not `[a-z0-9-]`, 1 to 64 characters.
    BadId,
    /// The text is not a record: bad JSON, a missing field, a wrong type or an unknown mode.
    Json(String),
}

/// Whether `id` is a valid app id: `[a-z0-9-]`, 1 to 64 characters, not starting with `-`.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The arguments `ember-web-window` opens the app `id` with.
pub fn launch_args(id: &str) -> Vec<String> {
    vec!["--app".to_string(), id.to_string()]
}

/// The app's own folder under the client's data dir.
pub fn app_dir(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("ember").join("apps").join(id)
}

/// The record file of an app.
pub fn record_path(data_dir: &Path, id: &str) -> PathBuf {
    app_dir(data_dir, id).join("app.json")
}

/// A title made safe as a file name: path separators, control characters and the characters
/// Windows refuses become `_`; leading and trailing dots and spaces go; empty becomes `app`.
pub fn file_name_for(title: &str) -> String {
    let s: String = title
        .chars()
        .map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    let s = s.trim_matches(|c| c == '.' || c == ' ');
    if s.is_empty() { "app".to_string() } else { s.to_string() }
}

/// Where the OS entry goes on `os`, given the user's home folder (and on Windows, `%APPDATA%`).
/// `None` on an OS with no entry made here (Android and iOS install through their own paths).
pub fn os_entry_path(os: Os, home: &Path, appdata: Option<&Path>, rec: &InstallRecord) -> Option<PathBuf> {
    match os {
        Os::MacOs => Some(
            home.join("Applications")
                .join("Ember Apps")
                .join(format!("{}.app", file_name_for(&rec.title))),
        ),
        Os::Windows => Some(
            appdata?
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Ember Apps")
                .join(format!("{}.lnk", file_name_for(&rec.title))),
        ),
        Os::Linux => Some(
            home.join(".local")
                .join("share")
                .join("applications")
                .join(format!("dev.darkpyonix.ember.app.{}.desktop", rec.id)),
        ),
        _ => None,
    }
}

// ---- Linux ----

fn desktop_quote(arg: &str) -> String {
    let reserved = |c: char| " \t\n\"'\\><~|&;$*?#()`".contains(c);
    if !arg.is_empty() && !arg.chars().any(reserved) {
        return arg.replace('%', "%%");
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn desktop_value(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t").replace('\r', "\\r")
}

/// The `.desktop` file text for `rec`, starting `exe` with the record's [`InstallRecord::args`]; `icon` is
/// an absolute path.
pub fn desktop_entry(rec: &InstallRecord, exe: &Path, icon: Option<&Path>) -> String {
    let mut exec = desktop_quote(&exe.to_string_lossy());
    for a in rec.args() {
        exec.push(' ');
        exec.push_str(&desktop_quote(&a));
    }
    let mut s = String::from("[Desktop Entry]\nType=Application\n");
    s.push_str(&format!("Name={}\n", desktop_value(&rec.title)));
    s.push_str(&format!("Exec={}\n", desktop_value(&exec)));
    if let Some(i) = icon {
        s.push_str(&format!("Icon={}\n", desktop_value(&i.to_string_lossy())));
    }
    s.push_str("Terminal=false\nCategories=Network;\n");
    s.push_str(&format!("X-Ember-App={}\n", rec.id));
    s
}

// ---- macOS ----

/// The files of a macOS `.app` bundle, inside `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacBundle {
    pub root: PathBuf,
    pub info_plist: PathBuf,
    /// The executable shell script (mode 0755).
    pub launcher: PathBuf,
    /// Where the icon goes, if there is one.
    pub icon: PathBuf,
}

/// The executable's name inside the bundle.
pub const MAC_LAUNCHER: &str = "ember-app";

/// The bundle layout under `root` (the `.app` path from [`os_entry_path`]).
pub fn mac_bundle(root: &Path) -> MacBundle {
    let contents = root.join("Contents");
    MacBundle {
        root: root.to_path_buf(),
        info_plist: contents.join("Info.plist"),
        launcher: contents.join("MacOS").join(MAC_LAUNCHER),
        icon: contents.join("Resources").join("app.icns"),
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The bundle identifier of an app.
pub fn bundle_id(id: &str) -> String {
    format!("dev.darkpyonix.ember.app.{id}")
}

/// The `Info.plist` text for `rec`; `has_icon` adds `CFBundleIconFile`.
pub fn info_plist(rec: &InstallRecord, has_icon: bool) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    let mut kv = |k: &str, v: &str| {
        s.push_str(&format!("\t<key>{k}</key>\n\t<string>{}</string>\n", xml_escape(v)));
    };
    kv("CFBundleIdentifier", &bundle_id(&rec.id));
    kv("CFBundleName", &rec.title);
    kv("CFBundleDisplayName", &rec.title);
    kv("CFBundleExecutable", MAC_LAUNCHER);
    kv("CFBundlePackageType", "APPL");
    kv("CFBundleInfoDictionaryVersion", "6.0");
    kv("CFBundleVersion", "1");
    if has_icon {
        kv("CFBundleIconFile", "app.icns");
    }
    s.push_str("</dict>\n</plist>\n");
    s
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The launcher script: `exec <exe>` with the record's [`InstallRecord::args`].
pub fn mac_launcher_script(rec: &InstallRecord, exe: &Path) -> String {
    let mut line = format!("exec {}", sh_quote(&exe.to_string_lossy()));
    for a in rec.args() {
        line.push(' ');
        line.push_str(&sh_quote(&a));
    }
    format!("#!/bin/sh\n{line}\n")
}

// ---- Windows ----

/// What a Start-menu shortcut holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsShortcut {
    pub target: PathBuf,
    /// The argument string, quoted by the `CommandLineToArgvW` rules.
    pub arguments: String,
    pub description: String,
    pub icon: Option<PathBuf>,
    /// The AppUserModelID, so the window groups under the shortcut on the taskbar.
    pub app_user_model_id: String,
}

fn win_quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// The Start-menu shortcut for `rec`, starting `exe` with the record's [`InstallRecord::args`].
pub fn windows_shortcut(rec: &InstallRecord, exe: &Path, icon: Option<&Path>) -> WindowsShortcut {
    WindowsShortcut {
        target: exe.to_path_buf(),
        arguments: rec.args().iter().map(|a| win_quote(a)).collect::<Vec<_>>().join(" "),
        description: rec.title.clone(),
        icon: icon.map(Path::to_path_buf),
        app_user_model_id: bundle_id(&rec.id),
    }
}

// ---- Record JSON ----

impl InstallRecord {
    /// The arguments the app's program is started with: `--app <id>` for the window, none for a
    /// native app, which is a program of its own.
    pub fn args(&self) -> Vec<String> {
        match self.mode {
            AppMode::OnlinePage | AppMode::OfflinePage => launch_args(&self.id),
            AppMode::Native => vec![],
        }
    }

    /// The record as one JSON object, fields in declaration order.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("an InstallRecord always serializes")
    }

    /// Parses a record; unknown keys are skipped, so a later field does not break an older
    /// client. A record whose id is not [`valid_id`] is refused, since the id names folders.
    pub fn from_json(text: &str) -> Result<InstallRecord, AppEntryError> {
        let rec: InstallRecord = serde_json::from_str(text).map_err(|e| AppEntryError::Json(e.to_string()))?;
        if !valid_id(&rec.id) {
            return Err(AppEntryError::BadId);
        }
        Ok(rec)
    }
}
