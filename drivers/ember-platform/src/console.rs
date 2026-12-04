//! The terminal a process runs in, seen from inside it: its size, raw input and resizes (SPEC
//! `FR-X8`: the `ember-server-cli` shim relays its terminal to a PTY on the server the same way
//! on every OS).
//!
//! On Unix the terminal is the tty on standard input and output: the size comes from
//! `TIOCGWINSZ`, raw mode from `cfmakeraw`, and a resize from `SIGWINCH`. On Windows it is the
//! console: the size is the visible window of the screen buffer, raw mode turns off line input,
//! echo and Ctrl-C processing and turns on virtual terminal input and output (so keys arrive as
//! the escape sequences a PTY expects and the server's output renders), and a resize is seen by
//! reading the size again every [`RESIZE_POLL`], because the console reports resizes only as
//! input records that a byte reader of standard input never sees.
//!
//! [`ask`] asks the person at the terminal a yes or no question on the terminal itself (`/dev/tty`
//! on Unix, `CONIN$` and `CONOUT$` on Windows), so it works whatever standard input and output
//! are redirected to.

use std::io::IsTerminal;
use std::time::Duration;

use crate::types::PtySize;

/// How often Windows reads the console size to notice a resize.
pub const RESIZE_POLL: Duration = Duration::from_millis(250);

/// Whether standard input and output are both a terminal (a tty, or the Windows console).
pub fn is_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// The size of the terminal on standard output; `None` when it is not a terminal.
#[cfg(unix)]
pub fn size() -> Option<PtySize> {
    // SAFETY: TIOCGWINSZ fills a winsize; a failure leaves it unread.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) != 0
            || ws.ws_row == 0
            || ws.ws_col == 0
        {
            return None;
        }
        Some(PtySize {
            rows: ws.ws_row,
            cols: ws.ws_col,
        })
    }
}

/// The size of the console window on standard output; `None` when it is not a console.
#[cfg(windows)]
pub fn size() -> Option<PtySize> {
    use windows_sys::Win32::System::Console::{
        GetConsoleScreenBufferInfo, GetStdHandle, CONSOLE_SCREEN_BUFFER_INFO, STD_OUTPUT_HANDLE,
    };
    // SAFETY: GetConsoleScreenBufferInfo fills the struct for a console handle and fails otherwise.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(out, &mut info) == 0 {
            return None;
        }
        let rows = i32::from(info.srWindow.Bottom) - i32::from(info.srWindow.Top) + 1;
        let cols = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
        (rows > 0 && cols > 0).then(|| PtySize {
            rows: rows as u16,
            cols: cols as u16,
        })
    }
}

/// The terminal in raw mode until dropped, which restores it.
#[cfg(unix)]
pub struct RawMode(libc::termios);

#[cfg(unix)]
impl RawMode {
    /// `None` when standard input is not a terminal or its mode cannot be changed.
    pub fn enter() -> Option<RawMode> {
        // SAFETY: tcgetattr and tcsetattr on stdin with a termios they filled.
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut saved) != 0 {
                return None;
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(RawMode(saved))
        }
    }
}

#[cfg(unix)]
impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: restores the termios read in enter.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0);
        }
    }
}

/// The console in raw mode until dropped, which restores both modes.
#[cfg(windows)]
pub struct RawMode {
    input: u32,
    output: u32,
}

#[cfg(windows)]
impl RawMode {
    /// `None` when standard input or output is not a console or its mode cannot be changed.
    pub fn enter() -> Option<RawMode> {
        use windows_sys::Win32::System::Console::{
            GetConsoleMode, GetStdHandle, SetConsoleMode, DISABLE_NEWLINE_AUTO_RETURN,
            ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_PROCESSED_OUTPUT,
            ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_INPUT_HANDLE,
            STD_OUTPUT_HANDLE,
        };
        // SAFETY: Get/SetConsoleMode on the standard handles with modes they returned.
        unsafe {
            let stdin = GetStdHandle(STD_INPUT_HANDLE);
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            let (mut input, mut output) = (0u32, 0u32);
            if GetConsoleMode(stdin, &mut input) == 0 || GetConsoleMode(stdout, &mut output) == 0 {
                return None;
            }
            let raw_input = (input
                & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
                | ENABLE_VIRTUAL_TERMINAL_INPUT;
            let raw_output = output
                | ENABLE_PROCESSED_OUTPUT
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                | DISABLE_NEWLINE_AUTO_RETURN;
            if SetConsoleMode(stdin, raw_input) == 0 {
                return None;
            }
            if SetConsoleMode(stdout, raw_output) == 0 {
                SetConsoleMode(stdin, input);
                return None;
            }
            Some(RawMode { input, output })
        }
    }
}

#[cfg(windows)]
impl Drop for RawMode {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::{
            GetStdHandle, SetConsoleMode, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        // SAFETY: restores the modes read in enter.
        unsafe {
            SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), self.input);
            SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), self.output);
        }
    }
}

/// The terminal's resizes, as new sizes.
pub struct Resizes {
    #[cfg(unix)]
    winch: tokio::signal::unix::Signal,
    #[cfg(windows)]
    tick: tokio::time::Interval,
    last: Option<PtySize>,
}

impl Resizes {
    /// Starts watching; `last` is the size the caller already knows. Must run inside a tokio
    /// runtime.
    pub fn new(last: Option<PtySize>) -> std::io::Result<Resizes> {
        Ok(Resizes {
            #[cfg(unix)]
            winch: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?,
            #[cfg(windows)]
            tick: tokio::time::interval(RESIZE_POLL),
            last,
        })
    }

    /// Waits for the next size that differs from the last one.
    pub async fn next(&mut self) -> PtySize {
        loop {
            #[cfg(unix)]
            self.winch.recv().await;
            #[cfg(windows)]
            self.tick.tick().await;
            if let Some(now) = size().filter(|now| Some(*now) != self.last) {
                self.last = Some(now);
                return now;
            }
        }
    }
}

/// Whether an answer line means yes: `y` or `yes` in any case, around spaces. Anything else,
/// an empty line included, is no.
pub fn is_yes(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Writes `prompt` and ` [y/N] ` to the terminal and reads one line of answer from it, in the
/// terminal's normal (line) mode. Blocks until the person answers.
pub fn ask(prompt: &str) -> std::io::Result<bool> {
    use std::io::{BufRead, Write};
    let (input, mut output) = open_terminal()?;
    write!(output, "{prompt} [y/N] ")?;
    output.flush()?;
    let mut line = String::new();
    std::io::BufReader::new(input).read_line(&mut line)?;
    Ok(is_yes(&line))
}

#[cfg(unix)]
fn open_terminal() -> std::io::Result<(std::fs::File, std::fs::File)> {
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")?;
    let output = tty.try_clone()?;
    Ok((tty, output))
}

#[cfg(windows)]
fn open_terminal() -> std::io::Result<(std::fs::File, std::fs::File)> {
    let input = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")?;
    let output = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")?;
    Ok((input, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_x8_only_y_or_yes_is_yes() {
        for yes in ["y", "Y\n", " yes \r\n", "YES"] {
            assert!(is_yes(yes), "{yes:?}");
        }
        for no in ["", "\n", "n", "no", "yep", "y es"] {
            assert!(!is_yes(no), "{no:?}");
        }
    }

    #[test]
    fn fr_x8_a_process_without_a_terminal_has_no_size_and_no_raw_mode() {
        // Test runners give the test process pipes, not a terminal; where they do not, there is
        // nothing to check here.
        if is_terminal() {
            return;
        }
        assert!(RawMode::enter().is_none() || std::io::stdin().is_terminal());
        if !std::io::stdout().is_terminal() {
            assert_eq!(size(), None);
        }
    }

    #[tokio::test]
    async fn fr_x8_resizes_start_in_a_runtime() {
        assert!(Resizes::new(None).is_ok());
    }
}
