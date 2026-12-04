//! A node's web page opens in Rivet, the Ember browser (SPEC `FR-L18.5`, `FR-R6`, #12).
//!
//! Rivet (LogitAI/rivet-browser) is a separate program on this device. Its installer puts
//! `rivet-launcher.exe` in `%ProgramFiles%\Rivet Browser` (`rivet/installer/windows/rivet.wxs`,
//! `INSTALLFOLDER` under `ProgramFiles64Folder`) and registers `"rivet-launcher.exe" --open-link
//! "%1"` for links handed over by other apps (`rivet/cli/src/open_link.rs`). The client runs the
//! same command, so the link reaches a running Rivet window of the saved browser, or the window
//! the saved session opens, and Rivet's link rules pick the space.
//!
//! Rivet is found only at that fixed place, never by searching `PATH`, so a stray program of the
//! same name is never run, and there is no path setting (owner, Q-R19). Where it is not found a
//! person's link opens in the system browser and an agent gets no browser, with the reason shown
//! (owner, Q-R16 and Q-R18, `FR-R6` (3)). A loopback address of another computer is refused with
//! the reason shown, never opened on this device's own network, until Rivet takes a proxy (owner,
//! Q-R20, `FR-R6` (4)).

use std::path::{Path, PathBuf};

/// The folder Rivet's installer creates under Program Files.
pub const INSTALL_FOLDER: &str = "Rivet Browser";
/// The launcher program inside [`INSTALL_FOLDER`].
pub const LAUNCHER: &str = "rivet-launcher.exe";
/// The option the launcher takes a link with (Rivet `open_link::OPEN_LINK`).
pub const OPEN_LINK: &str = "--open-link";

/// Rivet's launcher below `program_files` when that file exists. `None` without a Program Files
/// folder (every OS but Windows) or without the file.
pub fn launcher_in(program_files: Option<&Path>, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let path = program_files?.join(INSTALL_FOLDER).join(LAUNCHER);
    exists(&path).then_some(path)
}

/// Rivet's launcher on this device: `%ProgramFiles%\Rivet Browser\rivet-launcher.exe` on Windows.
pub fn launcher() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    launcher_in(program_files_from(std::env::var_os).as_deref(), Path::is_file)
}

/// The 64-bit Program Files folder, where Rivet's installer puts it (`ProgramFiles64Folder`).
/// `ProgramW6432` names it even in a 32-bit process, whose `ProgramFiles` is the x86 folder;
/// `ProgramFiles` is used when `ProgramW6432` is unset. An empty value counts as unset.
pub fn program_files_from(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    ["ProgramW6432", "ProgramFiles"]
        .into_iter()
        .filter_map(&env)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Whether `url` is an `http` or `https` address with no user name, password, space or control
/// character, the only kind the client hands to Rivet (`FR-L18` (a)).
pub fn is_web_address(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let rest = match lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) {
        Some(rest) => rest,
        None => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority.contains('@')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The launcher's arguments for `url`: exactly `["--open-link", url]`, one argument each, never a
/// shell string. `None` for an address that is not a plain web address.
pub fn open_link_arguments(url: &str) -> Option<Vec<String>> {
    is_web_address(url).then(|| vec![OPEN_LINK.to_owned(), url.to_owned()])
}

/// Where a web page went.
#[derive(Debug, PartialEq, Eq)]
pub enum Opened {
    /// Rivet's launcher was started with the address.
    Rivet,
    /// Rivet is not installed here, so the system browser opened it.
    SystemBrowser,
}

/// Opens `url` in Rivet when `launcher` is given, else with `system`. A launcher that fails to
/// start is an error, never a silent switch to the system browser.
pub fn open_with(
    url: &str,
    launcher: Option<&Path>,
    spawn: impl FnOnce(&Path, &[String]) -> std::io::Result<()>,
    system: impl FnOnce(&str) -> std::io::Result<()>,
) -> std::io::Result<Opened> {
    match launcher {
        Some(launcher) => {
            let arguments = open_link_arguments(url).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a web address")
            })?;
            spawn(launcher, &arguments)?;
            Ok(Opened::Rivet)
        }
        None => system(url).map(|()| Opened::SystemBrowser),
    }
}

/// Who asks for a page: a person in the client, or an agent (D6 agent browser use).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opener {
    Person,
    Agent,
}

/// Shown when an agent asks for a browser on a device without Rivet (`FR-R6` (3), Q-R16).
pub const AGENT_NEEDS_RIVET: &str = "이 기기에 Rivet이 없어 에이전트가 브라우저를 쓸 수 없습니다";
/// Shown when a page is another computer's loopback address (`FR-R6` (4), Q-R20).
pub const REMOTE_LOOPBACK: &str =
    "다른 컴퓨터의 루프백 주소는 Rivet이 그 컴퓨터를 거쳐 열 수 있을 때까지 열 수 없습니다";

/// Why a page was not opened; the text is shown to the user as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// An agent asked on a device without Rivet.
    AgentNeedsRivet,
    /// The address is a loopback address and the computer is not this device.
    RemoteLoopback,
}

impl Refused {
    pub fn reason(self) -> &'static str {
        match self {
            Refused::AgentNeedsRivet => AGENT_NEEDS_RIVET,
            Refused::RemoteLoopback => REMOTE_LOOPBACK,
        }
    }
}

/// Whether the host of the web address `url` is a loopback host (`localhost`, `127.0.0.0/8`,
/// `::1`).
pub fn has_loopback_host(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.rsplit_once(':').map_or(authority, |(h, _)| h),
    };
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The rules before any program runs: another computer's loopback address is refused for
/// everyone (no direct connection on this device's network), and an agent is refused where Rivet
/// is missing. A person's ordinary link is never refused here.
pub fn check(url: &str, opener: Opener, on_this_device: bool, rivet_found: bool) -> Result<(), Refused> {
    if !on_this_device && has_loopback_host(url) {
        return Err(Refused::RemoteLoopback);
    }
    if opener == Opener::Agent && !rivet_found {
        return Err(Refused::AgentNeedsRivet);
    }
    Ok(())
}

/// Why opening a page failed: a rule refused it (the reason is for the screen), or the program
/// failed to start (the error is for the debug log).
#[derive(Debug)]
pub enum OpenError {
    Refused(Refused),
    Failed(std::io::Error),
}

/// Opens a node's web page for a person: in Rivet when it is installed on this device, else in
/// the system browser. `on_this_device` says whether the page's computer is this device. The
/// launcher's own error goes to the debug log, not the screen.
pub fn open_page(url: &str, on_this_device: bool) -> Result<Opened, OpenError> {
    let found = launcher();
    check(url, Opener::Person, on_this_device, found.is_some()).map_err(OpenError::Refused)?;
    open_with(
        url,
        found.as_deref(),
        |launcher, arguments| {
            std::process::Command::new(launcher)
                .args(arguments)
                .spawn()
                .map(|_| ())
                .inspect_err(|e| tracing::debug!("rivet launcher {}: {e}", launcher.display()))
        },
        ember_platform::open::url,
    )
    .map_err(OpenError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn fr_r6_the_launcher_is_found_only_in_the_install_folder() {
        let pf = Path::new(r"C:\Program Files");
        let want = pf.join("Rivet Browser").join("rivet-launcher.exe");
        let seen = RefCell::new(Vec::new());
        let found = launcher_in(Some(pf), |p| {
            seen.borrow_mut().push(p.to_path_buf());
            true
        });
        assert_eq!(found, Some(want.clone()));
        assert_eq!(*seen.borrow(), vec![want]);
        assert_eq!(launcher_in(Some(pf), |_| false), None);
        assert_eq!(launcher_in(None, |_| true), None);
    }

    #[test]
    fn fr_r6_only_plain_web_addresses_are_handed_over() {
        assert!(is_web_address("http://127.0.0.1:3000/"));
        assert!(is_web_address("https://dev.example.com/a?b=1#c"));
        assert!(is_web_address("HTTP://localhost:8080"));
        assert!(!is_web_address("file:///C:/x.html"));
        assert!(!is_web_address("javascript:alert(1)"));
        assert!(!is_web_address("http://user:pw@host/"));
        assert!(!is_web_address("http://"));
        assert!(!is_web_address("http://a b/"));
        assert!(!is_web_address("--open-link"));
    }

    #[test]
    fn fr_r6_the_launcher_gets_exactly_open_link_and_the_address() {
        let url = "http://127.0.0.1:3000/app";
        let calls = RefCell::new(Vec::new());
        let system_called = RefCell::new(false);
        let opened = open_with(
            url,
            Some(Path::new(r"C:\Program Files\Rivet Browser\rivet-launcher.exe")),
            |l, a| {
                calls.borrow_mut().push((l.to_path_buf(), a.to_vec()));
                Ok(())
            },
            |_| {
                *system_called.borrow_mut() = true;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(opened, Opened::Rivet);
        let calls = calls.into_inner();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, vec!["--open-link".to_owned(), url.to_owned()]);
        assert!(!*system_called.borrow());
    }

    #[test]
    fn fr_r6_a_failed_launcher_is_an_error_not_the_system_browser() {
        let system_called = RefCell::new(false);
        let result = open_with(
            "http://127.0.0.1:3000/",
            Some(Path::new("rivet-launcher.exe")),
            |_, _| Err(std::io::Error::other("gone")),
            |_| {
                *system_called.borrow_mut() = true;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!*system_called.borrow());
    }

    #[test]
    fn fr_r6_a_non_web_address_never_reaches_the_launcher() {
        let result = open_with(
            "http://user:pw@host/",
            Some(Path::new("rivet-launcher.exe")),
            |_, _| panic!("launcher must not run"),
            |_| panic!("system browser must not run"),
        );
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn fr_r6_without_rivet_the_system_browser_opens_the_page() {
        let got = RefCell::new(None);
        let opened = open_with(
            "http://127.0.0.1:3000/",
            None,
            |_, _| panic!("no launcher"),
            |u| {
                *got.borrow_mut() = Some(u.to_owned());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(opened, Opened::SystemBrowser);
        assert_eq!(got.into_inner().as_deref(), Some("http://127.0.0.1:3000/"));
    }

    #[test]
    fn fr_r6_the_64_bit_program_files_is_preferred() {
        let env = |name: &str| match name {
            "ProgramW6432" => Some(std::ffi::OsString::from(r"C:\Program Files")),
            "ProgramFiles" => Some(std::ffi::OsString::from(r"C:\Program Files (x86)")),
            _ => None,
        };
        assert_eq!(program_files_from(env), Some(PathBuf::from(r"C:\Program Files")));
        let only = |name: &str| (name == "ProgramFiles").then(|| std::ffi::OsString::from(r"C:\PF"));
        assert_eq!(program_files_from(only), Some(PathBuf::from(r"C:\PF")));
        let empty = |name: &str| (name == "ProgramW6432").then(std::ffi::OsString::new);
        assert_eq!(program_files_from(empty), None);
        assert_eq!(program_files_from(|_| None), None);
    }

    #[test]
    fn fr_r6_control_characters_are_never_handed_over() {
        assert!(!is_web_address("http://127.0.0.1:3000/\u{0}x"));
        assert!(!is_web_address("http://127.0.0.1:3000/\u{7f}"));
        assert!(!is_web_address("http://127.0.0.1:3000/\u{85}"));
    }

    #[test]
    fn fr_r6_an_agent_gets_no_browser_where_rivet_is_missing() {
        let url = "https://example.com/";
        assert_eq!(check(url, Opener::Agent, true, false), Err(Refused::AgentNeedsRivet));
        assert_eq!(Refused::AgentNeedsRivet.reason(), AGENT_NEEDS_RIVET);
        assert!(!AGENT_NEEDS_RIVET.is_empty());
        assert_eq!(check(url, Opener::Agent, true, true), Ok(()));
    }

    #[test]
    fn fr_r6_a_person_keeps_the_system_browser_where_rivet_is_missing() {
        assert_eq!(check("https://example.com/", Opener::Person, false, false), Ok(()));
        assert_eq!(check("http://10.0.0.5:3000/", Opener::Person, false, false), Ok(()));
        assert_eq!(check("http://127.0.0.1:3000/", Opener::Person, true, false), Ok(()));
    }

    #[test]
    fn fr_r6_a_remote_loopback_address_is_refused_with_a_reason() {
        for url in [
            "http://127.0.0.1:3000/",
            "http://127.1.2.3:80",
            "http://localhost:5173/x",
            "http://app.localhost:8080",
            "http://[::1]:8080/",
        ] {
            for (opener, rivet) in [(Opener::Person, true), (Opener::Person, false), (Opener::Agent, true)] {
                assert_eq!(check(url, opener, false, rivet), Err(Refused::RemoteLoopback), "{url}");
            }
        }
        assert_eq!(Refused::RemoteLoopback.reason(), REMOTE_LOOPBACK);
        assert!(!has_loopback_host("http://192.168.0.2:3000/"));
        assert!(!has_loopback_host("http://[fe80::1]:3000/"));
        assert!(!has_loopback_host("http://localhost.example.com/"));
    }
}
