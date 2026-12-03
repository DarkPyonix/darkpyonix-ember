//! Installed web-screen apps: the install record and the OS app-list entry (SPEC `FR-L41.2`).
//!
//! Everything here is pure: it builds text and paths from an [`InstallRecord`] and an [`Os`],
//! and parses the record back. Writing the files, running the OS's refresh and removing them is
//! the caller's work, so every OS's layout is testable on any OS.

use std::path::{Path, PathBuf};

use crate::os::Os;

/// The build mode of an installed app (`FR-L41` (3)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    /// The app loads the live screen through the server.
    OnlinePage,
    /// The app carries the screen's snapshot and needs no network.
    OfflinePage,
    /// A dioxus-compose binary built by the fixed translator.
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRecord {
    /// `[a-z0-9-]`, 1 to 64 characters; also the folder name and the OS entry's file stem.
    pub id: String,
    /// The server's web screen id (`FR-S20`).
    pub screen: String,
    pub mode: AppMode,
    /// The name shown in the OS app list and in Ember's 앱 list.
    pub title: String,
    /// The icon file inside the app's folder, if the screen had one.
    pub icon: Option<String>,
    /// Every file or folder the install made outside the app's folder (the OS entry), removed
    /// on uninstall together with the app's folder.
    pub paths: Vec<String>,
}

/// Why a record or an id is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEntryError {
    BadId,
    BadJson(&'static str),
    MissingField(&'static str),
    BadMode,
}

/// Whether `id` is a valid app id: `[a-z0-9-]`, 1 to 64 characters, not starting with `-`.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The arguments the OS entry passes to `ember-web-window`.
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

/// The `.desktop` file text for `rec`, starting `exe --app <id>`; `icon` is an absolute path.
pub fn desktop_entry(rec: &InstallRecord, exe: &Path, icon: Option<&Path>) -> String {
    let mut exec = desktop_quote(&exe.to_string_lossy());
    for a in launch_args(&rec.id) {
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

/// The launcher script: `exec <exe> --app <id>`.
pub fn mac_launcher_script(rec: &InstallRecord, exe: &Path) -> String {
    let mut line = format!("exec {}", sh_quote(&exe.to_string_lossy()));
    for a in launch_args(&rec.id) {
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

/// The Start-menu shortcut for `rec`, starting `exe --app <id>`.
pub fn windows_shortcut(rec: &InstallRecord, exe: &Path, icon: Option<&Path>) -> WindowsShortcut {
    WindowsShortcut {
        target: exe.to_path_buf(),
        arguments: launch_args(&rec.id).iter().map(|a| win_quote(a)).collect::<Vec<_>>().join(" "),
        description: rec.title.clone(),
        icon: icon.map(Path::to_path_buf),
        app_user_model_id: bundle_id(&rec.id),
    }
}

// ---- Record JSON ----

fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl InstallRecord {
    /// The record as one JSON object.
    pub fn to_json(&self) -> String {
        let icon = self.icon.as_deref().map(json_str).unwrap_or_else(|| "null".to_string());
        let paths = self.paths.iter().map(|p| json_str(p)).collect::<Vec<_>>().join(",");
        format!(
            "{{\"id\":{},\"screen\":{},\"mode\":{},\"title\":{},\"icon\":{},\"paths\":[{}]}}",
            json_str(&self.id),
            json_str(&self.screen),
            json_str(self.mode.as_str()),
            json_str(&self.title),
            icon,
            paths
        )
    }

    /// Parses a record written by [`InstallRecord::to_json`]; unknown keys with string, null or
    /// string-array values are skipped, so a later field does not break an older client.
    pub fn from_json(text: &str) -> Result<InstallRecord, AppEntryError> {
        let mut p = Parser { s: text.as_bytes(), i: 0 };
        let (mut id, mut screen, mut mode, mut title, mut icon, mut paths) = (None, None, None, None, None, None);
        p.ws();
        p.eat(b'{')?;
        p.ws();
        if p.peek() == Some(b'}') {
            p.i += 1;
        } else {
            loop {
                p.ws();
                let key = p.string()?;
                p.ws();
                p.eat(b':')?;
                p.ws();
                let v = p.value()?;
                match (key.as_str(), v) {
                    ("id", Val::Str(s)) => id = Some(s),
                    ("screen", Val::Str(s)) => screen = Some(s),
                    ("mode", Val::Str(s)) => mode = Some(AppMode::parse(&s).ok_or(AppEntryError::BadMode)?),
                    ("title", Val::Str(s)) => title = Some(s),
                    ("icon", Val::Str(s)) => icon = Some(Some(s)),
                    ("icon", Val::Null) => icon = Some(None),
                    ("paths", Val::Arr(a)) => paths = Some(a),
                    ("id" | "screen" | "mode" | "title" | "icon" | "paths", _) => {
                        return Err(AppEntryError::BadJson("wrong type"))
                    }
                    _ => {}
                }
                p.ws();
                match p.next() {
                    Some(b',') => continue,
                    Some(b'}') => break,
                    _ => return Err(AppEntryError::BadJson("expected , or }")),
                }
            }
        }
        p.ws();
        if p.i != p.s.len() {
            return Err(AppEntryError::BadJson("trailing text"));
        }
        let id = id.ok_or(AppEntryError::MissingField("id"))?;
        if !valid_id(&id) {
            return Err(AppEntryError::BadId);
        }
        Ok(InstallRecord {
            id,
            screen: screen.ok_or(AppEntryError::MissingField("screen"))?,
            mode: mode.ok_or(AppEntryError::MissingField("mode"))?,
            title: title.ok_or(AppEntryError::MissingField("title"))?,
            icon: icon.unwrap_or(None),
            paths: paths.unwrap_or_default(),
        })
    }
}

enum Val {
    Str(String),
    Null,
    Arr(Vec<String>),
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn next(&mut self) -> Option<u8> {
        let c = self.peek();
        self.i += 1;
        c
    }
    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> Result<(), AppEntryError> {
        if self.next() == Some(c) { Ok(()) } else { Err(AppEntryError::BadJson("unexpected character")) }
    }
    fn value(&mut self) -> Result<Val, AppEntryError> {
        match self.peek() {
            Some(b'"') => Ok(Val::Str(self.string()?)),
            Some(b'n') => {
                if self.s[self.i..].starts_with(b"null") {
                    self.i += 4;
                    Ok(Val::Null)
                } else {
                    Err(AppEntryError::BadJson("bad literal"))
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut out = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(Val::Arr(out));
                }
                loop {
                    self.ws();
                    out.push(self.string()?);
                    self.ws();
                    match self.next() {
                        Some(b',') => continue,
                        Some(b']') => return Ok(Val::Arr(out)),
                        _ => return Err(AppEntryError::BadJson("expected , or ]")),
                    }
                }
            }
            _ => Err(AppEntryError::BadJson("unsupported value")),
        }
    }
    fn hex4(&mut self) -> Result<u32, AppEntryError> {
        let h = self.s.get(self.i..self.i + 4).ok_or(AppEntryError::BadJson("short escape"))?;
        let h = std::str::from_utf8(h).map_err(|_| AppEntryError::BadJson("bad escape"))?;
        self.i += 4;
        u32::from_str_radix(h, 16).map_err(|_| AppEntryError::BadJson("bad escape"))
    }
    fn string(&mut self) -> Result<String, AppEntryError> {
        self.eat(b'"')?;
        let mut out: Vec<u8> = Vec::new();
        loop {
            match self.next() {
                None => return Err(AppEntryError::BadJson("unterminated string")),
                Some(b'"') => break,
                Some(b'\\') => match self.next() {
                    Some(b'"') => out.push(b'"'),
                    Some(b'\\') => out.push(b'\\'),
                    Some(b'/') => out.push(b'/'),
                    Some(b'n') => out.push(b'\n'),
                    Some(b'r') => out.push(b'\r'),
                    Some(b't') => out.push(b'\t'),
                    Some(b'b') => out.push(8),
                    Some(b'f') => out.push(12),
                    Some(b'u') => {
                        let mut cp = self.hex4()?;
                        if (0xD800..0xDC00).contains(&cp) {
                            if self.next() != Some(b'\\') || self.next() != Some(b'u') {
                                return Err(AppEntryError::BadJson("lone surrogate"));
                            }
                            let lo = self.hex4()?;
                            if !(0xDC00..0xE000).contains(&lo) {
                                return Err(AppEntryError::BadJson("lone surrogate"));
                            }
                            cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                        }
                        let c = char::from_u32(cp).ok_or(AppEntryError::BadJson("bad escape"))?;
                        let mut b = [0u8; 4];
                        out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                    }
                    _ => return Err(AppEntryError::BadJson("bad escape")),
                },
                Some(c) if c < 0x20 => return Err(AppEntryError::BadJson("control character")),
                Some(c) => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| AppEntryError::BadJson("not UTF-8"))
    }
}
