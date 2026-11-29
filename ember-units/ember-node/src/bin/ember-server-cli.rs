//! `ember-server-cli`: the shim of a CLI registered on ember-server (SPEC `FR-X8`).
//!
//! The node links this binary under each registered command name in a directory in front of the
//! `PATH` of the processes the server starts ([`ember_node::server_cli`]). Run as `gh auth
//! status`, it sends the call to the node over `EMBER_SERVER_CLI_SOCKET` with the token in
//! `EMBER_SERVER_CLI_TOKEN`; the node passes it to the server, which runs its own `gh` with its
//! own login. This process relays its standard input, output and error, the terminal size (when
//! it runs in a terminal, the call gets a server PTY of that size and follows resizes) and exits
//! with the server process's status (128 + signal when it was killed). A refusal is printed and
//! ends the shim with 126 (access refused), 127 (the server does not have the command) or 1.

use std::ffi::OsString;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::process::exit;

use ember_network::work::{self as wire, exec_event, exec_input, input, output, Cancel, Empty, ExecInput, Input, Output, ServerCliCall};
use ember_node::server_cli::{refusal_exit_code, shim_hello, ENV_SOCKET, ENV_TOKEN};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

fn main() {
    let mut argv = std::env::args_os();
    let argv0 = argv.next().unwrap_or_default();
    let command = Path::new(&argv0).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let args: Vec<String> = argv.map(|a| a.to_string_lossy().into_owned()).collect();
    let (Some(socket), Ok(token)) = (std::env::var_os(ENV_SOCKET), std::env::var(ENV_TOKEN)) else {
        eprintln!("{command}: a CLI registered on the Ember server; it runs only in a terminal or command the server started");
        exit(127);
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("{command}: {error}");
            exit(1);
        }
    };
    let code = runtime.block_on(run(&command, args, socket, token));
    exit(code);
}

#[cfg(unix)]
async fn connect(socket: OsString) -> std::io::Result<impl AsyncRead + AsyncWrite + Send + 'static> {
    tokio::net::UnixStream::connect(socket).await
}

#[cfg(windows)]
async fn connect(socket: OsString) -> std::io::Result<impl AsyncRead + AsyncWrite + Send + 'static> {
    tokio::net::windows::named_pipe::ClientOptions::new().open(socket)
}

async fn run(command: &str, args: Vec<String>, socket: OsString, token: String) -> i32 {
    let stream = match connect(socket).await {
        Ok(stream) => stream,
        Err(error) => {
            eprintln!("{command}: the Ember node is not reachable: {error}");
            return 1;
        }
    };
    let (mut from_node, mut to_node) = tokio::io::split(stream);
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let pty = if terminal { tty::size() } else { None };
    let call = ServerCliCall {
        command: command.to_string(),
        args,
        pty,
        origin: Vec::new(),
        node_cwd: std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
    };
    if let Err(error) = shim_hello(&mut to_node, &token, call).await {
        eprintln!("{command}: {error}");
        return 1;
    }
    // Raw while the call runs, so keys reach the server's PTY as typed; restored on return.
    let _raw = pty.and_then(|_| tty::Raw::enter());

    let (inputs, mut pending) = mpsc::channel::<Input>(32);
    read_stdin(inputs.clone(), pty.is_none());
    #[cfg(unix)]
    tokio::spawn(forward_signals(inputs, pty.is_some()));
    #[cfg(not(unix))]
    drop(inputs);
    tokio::spawn(async move {
        while let Some(frame) = pending.recv().await {
            if wire::write_frame(&mut to_node, &frame).await.is_err() {
                return;
            }
        }
    });

    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    loop {
        let frame: Output = match wire::read_frame(&mut from_node).await {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => {
                eprintln!("\r\n{command}: the connection to the Ember server was lost");
                return 1;
            }
        };
        match &frame.kind {
            Some(output::Kind::Exec(wire::ExecEvent { kind: Some(event) })) => match event {
                exec_event::Kind::Started(_) => {}
                exec_event::Kind::Stdout(out) => {
                    let _ = stdout.write_all(&out.data).and_then(|()| stdout.flush());
                }
                exec_event::Kind::Stderr(out) => {
                    let _ = stderr.write_all(&out.data).and_then(|()| stderr.flush());
                }
                exec_event::Kind::Exit(status) => {
                    return match (status.code, status.signal) {
                        (Some(code), _) => code,
                        (None, Some(signal)) => 128 + signal,
                        (None, None) => 1,
                    };
                }
                exec_event::Kind::Error(message) => {
                    eprintln!("\r\n{command}: {message}");
                    return 1;
                }
            },
            Some(output::Kind::Refused(refused)) => {
                eprintln!("{command}: {}", refused.message);
                return refusal_exit_code(&frame);
            }
            _ => {}
        }
    }
}

fn exec(kind: exec_input::Kind) -> Input {
    Input { kind: Some(input::Kind::Exec(ExecInput { kind: Some(kind) })) }
}

/// Standard input to the call, on a thread because reading it blocks. With pipes, the end of
/// input closes the server process's stdin.
fn read_stdin(inputs: mpsc::Sender<Input>, pipes: bool) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => {
                    if pipes {
                        let _ = inputs.blocking_send(exec(exec_input::Kind::CloseStdin(Empty {})));
                    }
                    return;
                }
                Ok(n) => {
                    if inputs.blocking_send(exec(exec_input::Kind::Stdin(buf[..n].to_vec()))).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

/// A resize goes to the server's PTY; an interrupt without a terminal signals the server
/// process (in a terminal, Ctrl-C is a key the server's PTY turns into the signal); a hangup or
/// terminate cancels the call, which kills the server process.
#[cfg(unix)]
async fn forward_signals(inputs: mpsc::Sender<Input>, terminal: bool) {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut winch), Ok(mut int), Ok(mut term), Ok(mut hup)) = (
        signal(SignalKind::window_change()),
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) else {
        return;
    };
    loop {
        let frame = tokio::select! {
            _ = winch.recv() => match tty::size() {
                Some(size) if terminal => exec(exec_input::Kind::Resize(size)),
                _ => continue,
            },
            _ = int.recv() => exec(exec_input::Kind::Kill(libc::SIGINT)),
            _ = term.recv() => Input { kind: Some(input::Kind::Cancel(Cancel {})) },
            _ = hup.recv() => Input { kind: Some(input::Kind::Cancel(Cancel {})) },
        };
        if inputs.send(frame).await.is_err() {
            return;
        }
    }
}

#[cfg(unix)]
mod tty {
    use ember_network::work::PtySize;

    /// The size of the terminal on standard output.
    pub fn size() -> Option<PtySize> {
        // SAFETY: TIOCGWINSZ fills a winsize; a failure leaves it unread.
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) != 0 || ws.ws_row == 0 || ws.ws_col == 0 {
                return None;
            }
            Some(PtySize { rows: ws.ws_row.into(), cols: ws.ws_col.into() })
        }
    }

    /// Standard input in raw mode until dropped.
    pub struct Raw(libc::termios);

    impl Raw {
        pub fn enter() -> Option<Raw> {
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
                Some(Raw(saved))
            }
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            // SAFETY: restores the termios read in enter.
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0);
            }
        }
    }
}

/// On Windows the call runs with pipes: the console is not put in raw mode and no server PTY is
/// asked for.
#[cfg(not(unix))]
mod tty {
    use ember_network::work::PtySize;

    pub fn size() -> Option<PtySize> {
        None
    }

    pub struct Raw;

    impl Raw {
        pub fn enter() -> Option<Raw> {
            None
        }
    }
}
