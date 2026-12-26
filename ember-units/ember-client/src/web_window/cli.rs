//! The window's arguments and its lines to and from the app (SPEC `FR-L41.4` (1), (5)).

use ember_platform::app_entry::valid_id;

/// Executable file name of the window.
pub const BIN_NAME: &str = if cfg!(windows) { "ember-web-window.exe" } else { "ember-web-window" };

/// The exit code that says the user closed the window: the app then forgets its record. Any
/// other end keeps it.
pub const USER_CLOSED_EXIT_CODE: i32 = 3;

/// The line on the window's stdin that brings it forward.
pub const FOCUS_LINE: &str = "focus";

/// The line on the window's stdout when the user presses the conversation link.
pub const CONVERSATION_LINE: &str = "conversation";

const USAGE: &str = "usage: ember-web-window --screen <id> --title <text> [--session <id>] [--session-title <text>] [--with-app] | --app <id>";

/// What the window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Show {
    /// A web screen of the main server, opened from the app.
    Screen {
        screen: String,
        title: String,
        /// The conversation it came from: the bar links back to it.
        session: Option<String>,
        session_title: Option<String>,
    },
    /// An installed app, by the id of its record (`FR-L41.2`).
    App { id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub show: Show,
    /// The app holds this window's stdin and stdout, and the window ends with it.
    pub with_app: bool,
}

impl Args {
    /// The arguments that parse to this.
    pub fn to_args(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |flag: &str, value: &str| out.extend([flag.to_owned(), value.to_owned()]);
        match &self.show {
            Show::App { id } => push("--app", id),
            Show::Screen { screen, title, session, session_title } => {
                push("--screen", screen);
                push("--title", title);
                if let Some(session) = session {
                    push("--session", session);
                }
                if let Some(title) = session_title {
                    push("--session-title", title);
                }
            }
        }
        if self.with_app {
            out.push("--with-app".to_owned());
        }
        out
    }
}

/// Parses the arguments after the program's name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let (mut screen, mut title, mut session, mut session_title, mut app) = (None, None, None, None, None);
    let mut with_app = false;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let slot = match flag.as_str() {
            "--with-app" => {
                with_app = true;
                continue;
            }
            "--screen" => &mut screen,
            "--title" => &mut title,
            "--session" => &mut session,
            "--session-title" => &mut session_title,
            "--app" => &mut app,
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        };
        *slot = Some(args.next().ok_or_else(|| format!("{flag} requires a value\n{USAGE}"))?);
    }
    let show = match (app, screen, title) {
        (Some(id), None, None) if session.is_none() && session_title.is_none() => {
            if !valid_id(&id) {
                return Err(format!("not an app id: {id:?}"));
            }
            Show::App { id }
        }
        (None, Some(screen), Some(title)) => {
            // The id is the host of the page's address.
            if screen.is_empty() || !screen.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
                return Err(format!("not a web screen id: {screen:?}"));
            }
            Show::Screen { screen, title, session, session_title }
        }
        _ => return Err(USAGE.to_owned()),
    };
    Ok(Args { show, with_app })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Args, String> {
        parse(args.iter().map(|a| a.to_string()))
    }

    /// SPEC FR-L41.4 (1): the arguments the app writes are the ones the window reads.
    #[test]
    fn fr_l41_4_arguments_round_trip() {
        for args in [
            Args { show: Show::App { id: "sales".into() }, with_app: false },
            Args {
                show: Show::Screen { screen: "cli-jupyter".into(), title: "--title".into(), session: None, session_title: None },
                with_app: true,
            },
            Args {
                show: Show::Screen {
                    screen: "3f1e".into(),
                    title: "주간 사용량".into(),
                    session: Some("s1".into()),
                    session_title: Some("ember-지식".into()),
                },
                with_app: true,
            },
        ] {
            assert_eq!(parse(args.to_args()), Ok(args));
        }
        // The OS entry of an installed app starts the same window.
        assert_eq!(
            parse(ember_platform::app_entry::launch_args("sales")),
            Ok(Args { show: Show::App { id: "sales".into() }, with_app: false })
        );
    }

    /// SPEC FR-L41.4 (1): a missing, unknown or mixed argument is refused.
    #[test]
    fn fr_l41_4_bad_arguments_are_refused() {
        for bad in [
            &[][..],
            &["--screen", "w1"],
            &["--title", "t"],
            &["--screen"],
            &["--app", "../x"],
            &["--app", "a", "--screen", "w1", "--title", "t"],
            &["--app", "a", "--session", "s"],
            &["--screen", "a/b", "--title", "t"],
            &["--screen", "", "--title", "t"],
            &["--url", "https://example.com"],
        ] {
            assert!(parsed(bad).is_err(), "{bad:?}");
        }
    }
}
