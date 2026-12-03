//! Starting the app when the user logs in (SPEC `FR-P8` (4b), #1259): one entry per OS that the
//! OS reads at login.
//!
//! - macOS: a LaunchAgent, `~/Library/LaunchAgents/<id>.plist`, with `RunAtLoad`, limited to the
//!   graphical session (`Aqua`).
//! - Windows: the `<id>` value of `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, the
//!   command line Explorer starts at login.
//! - Linux: an XDG autostart entry, `$XDG_CONFIG_HOME/autostart/<id>.desktop` (else
//!   `~/.config/autostart/<id>.desktop`).
//!
//! The content of each entry is a pure function ([`launch_agent_plist`], [`run_value`],
//! [`autostart_desktop`]), so it is tested on any OS. The file entries are written under a home
//! folder the caller gives ([`install_in`], [`remove_in`], [`is_installed_in`]), so a test points
//! them at a temporary folder; [`install`], [`remove`] and [`is_installed`] use this OS and the
//! user's home. Android and iOS have no login item and answer `Unsupported`.

use std::io;
use std::path::{Path, PathBuf};

use crate::os::{self, Os};

/// The app's id: the LaunchAgent label, the `Run` value name and the autostart file name (the
/// `bundle.identifier` of `ember-units/ember-client/Dioxus.toml`).
pub const ID: &str = "dev.darkpyonix.ember";
/// The name the OS shows for the entry.
pub const NAME: &str = "Ember";

/// The key of the Windows `Run` value, under `HKEY_CURRENT_USER`.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// What starts at login: the program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginItem {
    /// The entry's id ([`ID`] for the app).
    pub id: String,
    /// The name shown for it ([`NAME`] for the app).
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl LoginItem {
    /// The app's own entry: [`ID`] and [`NAME`] for `program` with `args`.
    pub fn app(program: &Path, args: &[String]) -> Self {
        Self { id: ID.to_owned(), name: NAME.to_owned(), program: program.to_path_buf(), args: args.to_vec() }
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The LaunchAgent property list of `item` (macOS). `RunAtLoad` starts it when the agent is
/// loaded, which launchd does at login; `LimitLoadToSessionType` `Aqua` keeps it to the
/// graphical session (not an SSH login).
pub fn launch_agent_plist(item: &LoginItem) -> String {
    let mut argv = vec![item.program.to_string_lossy().into_owned()];
    argv.extend(item.args.iter().cloned());
    let args: String = argv.iter().map(|a| format!("\t\t<string>{}</string>\n", xml_escape(a))).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{label}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         {args}\
         \t</array>\n\
         \t<key>RunAtLoad</key>\n\
         \t<true/>\n\
         \t<key>LimitLoadToSessionType</key>\n\
         \t<string>Aqua</string>\n\
         \t<key>ProcessType</key>\n\
         \t<string>Interactive</string>\n\
         </dict>\n\
         </plist>\n",
        label = xml_escape(&item.id),
    )
}

/// One argument of a Windows command line, quoted as `CommandLineToArgvW` reads it back: bare
/// when it has no space, tab or quote, else in quotes with backslashes before a quote doubled.
fn windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut slashes = 0usize;
    for c in arg.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        if c == '"' {
            out.push_str(&"\\".repeat(slashes * 2 + 1));
        } else {
            out.push_str(&"\\".repeat(slashes));
        }
        out.push(c);
        slashes = 0;
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// The `Run` value of `item` (Windows): the command line Explorer starts at login. The program
/// is always in quotes, so a path with spaces (`C:\Users\A B\...`) is one program.
pub fn run_value(item: &LoginItem) -> String {
    let mut line = format!("\"{}\"", item.program.to_string_lossy());
    for a in &item.args {
        line.push(' ');
        line.push_str(&windows_arg(a));
    }
    line
}

/// One argument of a desktop entry's `Exec` key: in double quotes, with `"`, `` ` ``, `$` and
/// `\` escaped by a backslash (the quoting rule), then every backslash doubled (the string rule,
/// applied before quoting when read), and `%` written `%%` (a field code otherwise).
fn exec_arg(arg: &str) -> String {
    let mut quoted = String::from('"');
    for c in arg.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted.replace('\\', "\\\\").replace('%', "%%")
}

/// The XDG autostart entry of `item` (Linux).
pub fn autostart_desktop(item: &LoginItem) -> String {
    let mut exec = exec_arg(&item.program.to_string_lossy());
    for a in &item.args {
        exec.push(' ');
        exec.push_str(&exec_arg(a));
    }
    let name: String = item.name.chars().filter(|c| !c.is_control()).collect();
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         Exec={exec}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Where `os` reads the entry `id` from under `home`, for the OSes whose entry is a file:
/// macOS and Linux (`config_home` is `$XDG_CONFIG_HOME` when set). `None` for Windows (a
/// registry value) and the OSes with no login item.
pub fn entry_path(os: Os, home: &Path, config_home: Option<&Path>, id: &str) -> Option<PathBuf> {
    match os {
        Os::MacOs => Some(home.join("Library").join("LaunchAgents").join(format!("{id}.plist"))),
        Os::Linux | Os::Other => {
            let config = config_home.filter(|p| p.is_absolute()).map(Path::to_path_buf).unwrap_or_else(|| home.join(".config"));
            Some(config.join("autostart").join(format!("{id}.desktop")))
        }
        Os::Windows | Os::Android | Os::Ios => None,
    }
}

/// The entry's content for `os`, or `None` when `os` has no login item.
pub fn entry_content(os: Os, item: &LoginItem) -> Option<String> {
    match os {
        Os::MacOs => Some(launch_agent_plist(item)),
        Os::Windows => Some(run_value(item)),
        Os::Linux | Os::Other => Some(autostart_desktop(item)),
        Os::Android | Os::Ios => None,
    }
}

fn unsupported(os: Os) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("{os:?} has no login item"))
}

/// Writes `content` to `path` through a temporary file beside it, readable by its owner and
/// others as the OS's own login items are (launchd refuses an agent others can write).
fn write_entry(path: &Path, content: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, content.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
    }
    std::fs::rename(&tmp, path)
}

/// Installs `item` for `os` under `home` (`config_home`: `$XDG_CONFIG_HOME`), replacing an
/// entry of the same id. On Windows it sets the `Run` value of the user's registry.
pub fn install_in(os: Os, home: &Path, config_home: Option<&Path>, item: &LoginItem) -> io::Result<()> {
    let content = entry_content(os, item).ok_or_else(|| unsupported(os))?;
    match entry_path(os, home, config_home, &item.id) {
        Some(path) => write_entry(&path, &content),
        None if os == Os::Windows => registry::set(&item.id, &content),
        None => Err(unsupported(os)),
    }
}

/// Removes the entry `id` for `os` under `home`. An entry that is not there is no error.
pub fn remove_in(os: Os, home: &Path, config_home: Option<&Path>, id: &str) -> io::Result<()> {
    match entry_path(os, home, config_home, id) {
        Some(path) => match std::fs::remove_file(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
        None if os == Os::Windows => registry::delete(id),
        None => Err(unsupported(os)),
    }
}

/// Whether the entry `id` is installed for `os` under `home`.
pub fn is_installed_in(os: Os, home: &Path, config_home: Option<&Path>, id: &str) -> bool {
    match entry_path(os, home, config_home, id) {
        Some(path) => path.is_file(),
        None if os == Os::Windows => registry::get(id).is_some(),
        None => false,
    }
}

/// The user's home folder and `$XDG_CONFIG_HOME`, as this OS's login item is found from them.
/// Windows needs neither (the registry), so an empty path stands there.
fn homes() -> io::Result<(PathBuf, Option<PathBuf>)> {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty());
    if os::current() == Os::Windows {
        return Ok((PathBuf::new(), config));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set, so the login item has no folder"))?;
    Ok((home, config))
}

/// Starts `app_path` with `args` at this user's login (the app's entry, [`ID`]).
pub fn install(app_path: &Path, args: &[String]) -> io::Result<()> {
    let (home, config) = homes()?;
    install_in(os::current(), &home, config.as_deref(), &LoginItem::app(app_path, args))
}

/// Stops starting the app at login. Nothing installed is no error.
pub fn remove() -> io::Result<()> {
    let (home, config) = homes()?;
    remove_in(os::current(), &home, config.as_deref(), ID)
}

/// Whether the app's entry is installed.
pub fn is_installed() -> bool {
    homes().is_ok_and(|(home, config)| is_installed_in(os::current(), &home, config.as_deref(), ID))
}

/// The `Run` value in the user's registry (Windows). Elsewhere there is no registry, and every
/// call answers `Unsupported` (or nothing for [`registry::get`]).
pub mod registry {
    use std::io;

    #[cfg(windows)]
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Sets the `Run` value `name` to `command`.
    #[cfg(windows)]
    pub fn set(name: &str, command: &str) -> io::Result<()> {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
        let key = wide(super::RUN_KEY);
        let value = wide(name);
        let data = wide(command);
        // SAFETY: every pointer is to a NUL-terminated UTF-16 buffer that outlives the call, and
        // the size is the data's length in bytes, its NUL included, as REG_SZ asks.
        let status = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(status as i32))
        }
    }

    /// Deletes the `Run` value `name`; one that is not there is no error.
    #[cfg(windows)]
    pub fn delete(name: &str) -> io::Result<()> {
        use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};
        let key = wide(super::RUN_KEY);
        let value = wide(name);
        // SAFETY: both pointers are to NUL-terminated UTF-16 buffers that outlive the call.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(status as i32))
        }
    }

    /// The `Run` value `name`, when it is set.
    #[cfg(windows)]
    pub fn get(name: &str) -> Option<String> {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
        let key = wide(super::RUN_KEY);
        let value = wide(name);
        let mut buf = vec![0u16; 4096];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: the name pointers are NUL-terminated UTF-16 buffers, and `buf` holds `size`
        // bytes, which the call does not write past.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let len = (size as usize / 2).min(buf.len());
        let text = &buf[..len];
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        Some(String::from_utf16_lossy(&text[..end]))
    }

    #[cfg(not(windows))]
    pub fn set(_name: &str, _command: &str) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no Windows registry on this OS"))
    }

    #[cfg(not(windows))]
    pub fn delete(_name: &str) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no Windows registry on this OS"))
    }

    #[cfg(not(windows))]
    pub fn get(_name: &str) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(program: &str, args: &[&str]) -> LoginItem {
        LoginItem::app(Path::new(program), &args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    /// A folder under the repository's `.scratch/` that stands for the user's home.
    fn scratch_home() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::tempdir_in(root).unwrap()
    }

    /// SPEC FR-P8 (4b): the macOS entry is a LaunchAgent labelled with the app's id, starting the
    /// program with its arguments at load, in the graphical session only; text is XML-escaped.
    #[test]
    fn fr_p8_login_macos_entry_is_a_launch_agent() {
        let plist = launch_agent_plist(&item("/Applications/Ember.app/Contents/MacOS/ember-app", &["--a&b"]));
        assert!(plist.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist"), "{plist}");
        assert!(plist.contains("<key>Label</key>\n\t<string>dev.darkpyonix.ember</string>"), "{plist}");
        assert!(plist.contains(
            "<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/Applications/Ember.app/Contents/MacOS/ember-app</string>\n\t\t<string>--a&amp;b</string>\n\t</array>"
        ), "{plist}");
        assert!(plist.contains("<key>RunAtLoad</key>\n\t<true/>"));
        assert!(plist.contains("<key>LimitLoadToSessionType</key>\n\t<string>Aqua</string>"));
        assert!(!plist.contains("KeepAlive"), "a quit app is not started again");
        let path = entry_path(Os::MacOs, Path::new("/Users/me"), None, ID).unwrap();
        assert_eq!(path, Path::new("/Users/me/Library/LaunchAgents/dev.darkpyonix.ember.plist"));
    }

    /// SPEC FR-P8 (4b): the Windows entry is the `Run` value: the program in quotes, an argument
    /// quoted only when it needs it, as `CommandLineToArgvW` reads it back.
    #[test]
    fn fr_p8_login_windows_entry_is_the_run_value() {
        assert_eq!(run_value(&item(r"C:\Users\A B\AppData\Local\Ember\current\ember-app.exe", &[])), r#""C:\Users\A B\AppData\Local\Ember\current\ember-app.exe""#);
        assert_eq!(run_value(&item(r"C:\E\ember-app.exe", &["--x", "a b", r#"q"t"#, r"d\ "])), r#""C:\E\ember-app.exe" --x "a b" "q\"t" "d\ ""#);
        assert_eq!(windows_arg(""), r#""""#);
        assert_eq!(windows_arg(r"a\\"), r"a\\");
        assert_eq!(windows_arg(r"a b\"), r#""a b\\""#);
        assert_eq!(RUN_KEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
        assert_eq!(entry_path(Os::Windows, Path::new("C:/Users/me"), None, ID), None, "a registry value, not a file");
    }

    /// SPEC FR-P8 (4b): the Linux entry is an XDG autostart file whose `Exec` quotes every
    /// argument, escapes what the spec reserves and writes `%` as `%%`.
    #[test]
    fn fr_p8_login_linux_entry_is_an_xdg_autostart_file() {
        let desktop = autostart_desktop(&item("/opt/Ember Apps/ember-app", &["50%", "a\"b$c"]));
        assert!(desktop.starts_with("[Desktop Entry]\nType=Application\nName=Ember\n"), "{desktop}");
        assert!(desktop.contains("\nExec=\"/opt/Ember Apps/ember-app\" \"50%%\" \"a\\\\\"b\\\\$c\"\n"), "{desktop}");
        assert!(desktop.contains("\nTerminal=false\n") && desktop.contains("\nX-GNOME-Autostart-enabled=true\n"));
        assert_eq!(exec_arg(r"a\b"), r#""a\\\\b""#, "a literal backslash is four in the file");
        let home = Path::new("/home/me");
        assert_eq!(entry_path(Os::Linux, home, None, ID).unwrap(), Path::new("/home/me/.config/autostart/dev.darkpyonix.ember.desktop"));
        // `/xdg` is absolute on a Unix host only (`Path::is_absolute`).
        if cfg!(unix) {
            assert_eq!(
                entry_path(Os::Linux, home, Some(Path::new("/xdg")), ID).unwrap(),
                Path::new("/xdg/autostart/dev.darkpyonix.ember.desktop")
            );
        }
        assert_eq!(entry_path(Os::Linux, home, Some(Path::new("rel")), ID).unwrap(), Path::new("/home/me/.config/autostart/dev.darkpyonix.ember.desktop"), "a relative XDG_CONFIG_HOME is ignored, as the spec says");
    }

    /// SPEC FR-P8 (4b): Android and iOS have no login item.
    #[test]
    fn fr_p8_login_mobile_has_no_entry() {
        let home = Path::new("/h");
        for os in [Os::Android, Os::Ios] {
            assert_eq!(entry_content(os, &item("/a", &[])), None);
            assert_eq!(entry_path(os, home, None, ID), None);
            assert_eq!(install_in(os, home, None, &item("/a", &[])).unwrap_err().kind(), io::ErrorKind::Unsupported);
            assert!(!is_installed_in(os, home, None, ID));
        }
    }

    /// SPEC FR-P8 (4b): install writes the entry under the home it is given, a second install
    /// replaces it, and remove takes it away (twice is no error). macOS and Linux run on any OS.
    #[test]
    fn fr_p8_login_install_and_remove_against_a_temp_home() {
        for os in [Os::MacOs, Os::Linux] {
            let home = scratch_home();
            assert!(!is_installed_in(os, home.path(), None, ID));
            install_in(os, home.path(), None, &item("/old/ember-app", &[])).unwrap();
            let path = entry_path(os, home.path(), None, ID).unwrap();
            assert!(is_installed_in(os, home.path(), None, ID), "{os:?}");
            install_in(os, home.path(), None, &item("/new/ember-app", &[])).unwrap();
            let written = std::fs::read_to_string(&path).unwrap();
            assert_eq!(written, entry_content(os, &item("/new/ember-app", &[])).unwrap());
            assert!(!written.contains("/old/"), "the second install replaces the first");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
            }
            let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
            assert_eq!(leftovers.len(), 1, "no temporary file is left: {leftovers:?}");
            remove_in(os, home.path(), None, ID).unwrap();
            assert!(!is_installed_in(os, home.path(), None, ID));
            remove_in(os, home.path(), None, ID).unwrap();
        }
    }

    /// SPEC FR-P8 (4b): on Windows the entry is the user's `Run` value; a test value of its own
    /// name is set, read back and deleted.
    #[cfg(windows)]
    #[test]
    fn fr_p8_login_windows_run_value_round_trips() {
        let name = format!("{ID}.test-{}", std::process::id());
        let command = run_value(&item(r"C:\E B\ember-app.exe", &[]));
        registry::set(&name, &command).unwrap();
        assert_eq!(registry::get(&name).as_deref(), Some(command.as_str()));
        registry::delete(&name).unwrap();
        assert_eq!(registry::get(&name), None);
        registry::delete(&name).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn fr_p8_login_no_registry_off_windows() {
        assert_eq!(registry::set("x", "y").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert_eq!(registry::get("x"), None);
        assert_eq!(install_in(Os::Windows, Path::new(""), None, &item("/a", &[])).unwrap_err().kind(), io::ErrorKind::Unsupported);
    }
}
