//! The CLI endpoint of the client unit (INTENT D58, SPEC `FR-D5`).
//!
//! `src/bin/ember.rs` is one call into [`main_with_process`]. Everything else is here and runs
//! without a process: [`parse`] turns arguments into a [`Parsed`], [`run`] runs it against a
//! [`Context`] (the server URL and the token) and returns an [`Outcome`] (exit code, stdout,
//! stderr). The CLI reads the server only through [`crate::core::api::Api`], and finds its server
//! and token the way the GUI does ([`crate::app::config::AppConfig`], [`TokenLookup`]).

use serde_json::json;

use crate::core::api::{Api, ApiError};
use crate::core::token::TokenLookup;

pub const EXIT_OK: i32 = 0;
/// The server is unreachable or answered with an error.
pub const EXIT_FAILED: i32 = 1;
/// The arguments are wrong.
pub const EXIT_USAGE: i32 = 2;
/// The server refused the token (or none was found).
pub const EXIT_AUTH: i32 = 3;

pub const HELP: &str = "\
ember: the command line of Ember

USAGE:
    ember [OPTIONS] <COMMAND>

COMMANDS:
    status    Show whether the server is reachable, whether the token is accepted, and the session count

OPTIONS:
        --json           Print JSON instead of text
        --server <URL>   The main server (default: EMBER_SERVER_URL, else http://127.0.0.1:8740)
    -h, --help           Print this help
    -V, --version        Print the version

EXIT CODES:
    0 ok, 1 server unreachable or failed, 2 wrong arguments, 3 token refused

The token is found as the app finds it: EMBER_SERVER_TOKEN, else the server-token file.
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub command: Command,
    pub json: bool,
    pub server: Option<String>,
}

/// What a run printed and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn ok(stdout: String) -> Outcome {
        Outcome { code: EXIT_OK, stdout, stderr: String::new() }
    }
    fn err(code: i32, stderr: String) -> Outcome {
        Outcome { code, stdout: String::new(), stderr }
    }
}

/// Where the CLI reaches the server.
#[derive(Clone, PartialEq, Eq)]
pub struct Context {
    pub server_url: String,
    pub token: Option<String>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("server_url", &self.server_url)
            .field("token", &self.token.is_some())
            .finish()
    }
}

impl Context {
    /// The GUI's own resolution: its server URL and data folder, and its token lookup.
    pub fn from_process() -> Context {
        let config = crate::app::config::AppConfig::from_env();
        if let Some(dir) = &config.data_dir {
            crate::core::token::set_app_data_dir(dir);
        }
        Context { server_url: config.server_url, token: TokenLookup::from_process().token() }
    }
}

/// Arguments after the program name. `Err` carries the message for stderr.
pub fn parse(args: &[String]) -> Result<Parsed, String> {
    let mut json = false;
    let mut server = None;
    let mut command = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(Parsed { command: Command::Help, json, server }),
            "-V" | "--version" => return Ok(Parsed { command: Command::Version, json, server }),
            "--json" => json = true,
            "--server" => {
                let v = it.next().ok_or("--server needs a URL")?;
                server = Some(v.clone());
            }
            s if s.starts_with("--server=") => server = Some(s["--server=".len()..].to_string()),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            "status" => {
                if command.replace(Command::Status).is_some() {
                    return Err("only one command is allowed".into());
                }
            }
            s => return Err(format!("unknown command {s}")),
        }
    }
    match command {
        Some(command) => Ok(Parsed { command, json, server }),
        None => Err("no command given".into()),
    }
}

/// Runs `args` (after the program name) against `ctx`.
pub async fn run(args: &[String], ctx: &Context) -> Outcome {
    let parsed = match parse(args) {
        Ok(p) => p,
        Err(m) => return Outcome::err(EXIT_USAGE, format!("ember: {m}\nTry 'ember --help'.\n")),
    };
    match parsed.command {
        Command::Help => Outcome::ok(HELP.to_string()),
        Command::Version => Outcome::ok(format!("ember {}\n", env!("CARGO_PKG_VERSION"))),
        Command::Status => {
            let url = parsed.server.clone().unwrap_or_else(|| ctx.server_url.clone());
            status(&url, ctx.token.clone(), parsed.json).await
        }
    }
}

async fn status(url: &str, token: Option<String>, json_out: bool) -> Outcome {
    let api = match Api::with_token(url, token) {
        Ok(a) => a,
        Err(e) => return Outcome::err(EXIT_USAGE, format!("ember: {e}\n")),
    };
    let (reachable, authenticated, sessions, code, note) = match api.health().await {
        Err(e) => (false, None, None, EXIT_FAILED, Some(e.to_string())),
        Ok(_) => match api.sessions(None).await {
            Ok(list) => (true, Some(true), Some(list.len()), EXIT_OK, None),
            Err(e @ (ApiError::Unauthorized(_) | ApiError::Status { status: 401, .. })) => {
                (true, Some(false), None, EXIT_AUTH, Some(e.to_string()))
            }
            Err(e) => (true, None, None, EXIT_FAILED, Some(e.to_string())),
        },
    };
    let stdout = if json_out {
        let v = json!({ "server": url, "reachable": reachable, "authenticated": authenticated, "sessions": sessions });
        format!("{v}\n")
    } else {
        let yn = |b: bool| if b { "yes" } else { "no" };
        let mut s = format!("server: {url}\nreachable: {}\n", yn(reachable));
        if let Some(a) = authenticated {
            s.push_str(&format!("authenticated: {}\n", yn(a)));
        }
        if let Some(n) = sessions {
            s.push_str(&format!("sessions: {n}\n"));
        }
        s
    };
    let stderr = match (&note, json_out) {
        (Some(n), false) => format!("ember: {n}\n"),
        _ => String::new(),
    };
    Outcome { code, stdout, stderr }
}

/// The binary's body: arguments and environment of this process, a runtime, printing, the exit
/// code.
pub fn main_with_process() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ember: {e}");
            return EXIT_FAILED;
        }
    };
    let out = rt.block_on(run(&args, &Context::from_process()));
    print!("{}", out.stdout);
    eprint!("{}", out.stderr);
    out.code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_status_with_flags_in_any_order() {
        let p = parse(&a(&["--json", "status", "--server", "http://x:1"])).unwrap();
        assert_eq!(p, Parsed { command: Command::Status, json: true, server: Some("http://x:1".into()) });
        let p = parse(&a(&["status", "--server=http://y"])).unwrap();
        assert_eq!(p.server.as_deref(), Some("http://y"));
    }

    #[test]
    fn help_and_version_win() {
        assert_eq!(parse(&a(&["-h"])).unwrap().command, Command::Help);
        assert_eq!(parse(&a(&["status", "--version"])).unwrap().command, Command::Version);
    }

    #[test]
    fn wrong_arguments_are_errors() {
        assert!(parse(&a(&[])).is_err());
        assert!(parse(&a(&["nope"])).is_err());
        assert!(parse(&a(&["--bogus", "status"])).is_err());
        assert!(parse(&a(&["status", "--server"])).is_err());
        assert!(parse(&a(&["status", "status"])).is_err());
    }
}
