//! `ember-server-cli`: the shim of a CLI registered on ember-server (SPEC `FR-X8`). Its binary
//! is a call of [`main`], built beside `ember-node` and beside `ember-server` (whose composed
//! node takes work in the same process). It talks the work wire to a node and is no part of one,
//! so it is here and neither unit names the other for it (SPEC `FR-D1`).
//!
//! The node links this binary under each registered command name in a directory in front of the
//! `PATH` of the processes the server starts (`ember_node::server_cli`). Run as `gh auth
//! status`, it sends the call to the node over `EMBER_SERVER_CLI_SOCKET`, the socket of the
//! work it runs in, which names that work; the node passes it to the server, which runs its own `gh` with its
//! own login. This process relays its standard input, output and error, the terminal size (when
//! it runs in a terminal or the Windows console, it switches it to raw mode and the call gets a
//! server PTY of that size that follows resizes, through `ember_platform::console`) and exits
//! with the server process's status (128 + signal when it was killed). When the CLI's access is
//! ask and the work belongs to no session, the server asks first and this process puts the
//! question to the person on its terminal (no terminal: no). A refusal is printed and
//! ends the shim with 126 (access refused), 127 (the server does not have the command) or 1.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::exit;

use super::{
    self as wire, exec_event, exec_input, input, output, Cancel, Empty, Encoding, ExecInput, Input, Output, RefusalCode,
    ServerCliAnswer, ServerCliCall, Work,
};
use ember_platform::console;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

/// The variable that names the socket a shim connects to: its work's own.
pub const ENV_SOCKET: &str = "EMBER_SERVER_CLI_SOCKET";

/// The shim's process: the command is the name it was run as. Never returns.
pub fn main() -> ! {
    let mut argv = std::env::args_os();
    let argv0 = argv.next().unwrap_or_default();
    let command = Path::new(&argv0).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let args: Vec<String> = argv.map(|a| a.to_string_lossy().into_owned()).collect();
    let Some(socket) = std::env::var_os(ENV_SOCKET) else {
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
    let code = runtime.block_on(run(&command, args, socket));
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

async fn run(command: &str, args: Vec<String>, socket: OsString) -> i32 {
    let stream = match connect(socket).await {
        Ok(stream) => stream,
        Err(error) => {
            eprintln!("{command}: the Ember node is not reachable: {error}");
            return 1;
        }
    };
    let (mut from_node, mut to_node) = tokio::io::split(stream);
    let pty = if console::is_terminal() { console::size().map(wire_size) } else { None };
    let call = ServerCliCall {
        command: command.to_string(),
        args,
        pty,
        origin: Vec::new(),
        node_cwd: std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
        // The node sets it from node_cwd and the work's project root.
        project_cwd: String::new(),
    };
    if let Err(error) = shim_hello(&mut to_node, call).await {
        eprintln!("{command}: {error}");
        return 1;
    }
    // Until the process starts, the server may ask the person at this terminal (access ask with
    // no session), or refuse.
    loop {
        let frame: Output = match wire::read_frame(&mut from_node).await {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => {
                eprintln!("{command}: the connection to the Ember server was lost");
                return 1;
            }
        };
        match frame.kind {
            Some(output::Kind::Exec(wire::ExecEvent { kind: Some(exec_event::Kind::Started(_)) })) => break,
            Some(output::Kind::ServerCliAsk(ask)) => {
                let allow = answer(command, ask.prompt).await;
                let answer = Input { kind: Some(input::Kind::ServerCliAnswer(ServerCliAnswer { allow })) };
                if wire::write_frame(&mut to_node, &answer).await.is_err() {
                    eprintln!("{command}: the connection to the Ember server was lost");
                    return 1;
                }
            }
            Some(output::Kind::Refused(ref refused)) => {
                eprintln!("{command}: {}", refused.message);
                return refusal_exit_code(&frame);
            }
            Some(output::Kind::Exec(wire::ExecEvent { kind: Some(exec_event::Kind::Error(message)) })) => {
                eprintln!("{command}: {message}");
                return 1;
            }
            _ => {}
        }
    }

    // Raw while the call runs, so keys reach the server's PTY as typed; restored on return.
    let _raw = pty.and_then(|_| console::RawMode::enter());

    let (inputs, mut pending) = mpsc::channel::<Input>(32);
    read_stdin(inputs.clone(), pty.is_none());
    if pty.is_some() {
        if let Ok(resizes) = console::Resizes::new(console::size()) {
            tokio::spawn(forward_resizes(inputs.clone(), resizes));
        }
    }
    tokio::spawn(forward_signals(inputs));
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

/// Asks the person at this terminal, on the terminal itself; without a terminal the answer is no.
async fn answer(command: &str, prompt: String) -> bool {
    if !console::is_terminal() {
        eprintln!("{command}: {prompt} No terminal to answer on, so no.");
        return false;
    }
    match tokio::task::spawn_blocking(move || console::ask(&prompt)).await {
        Ok(Ok(allow)) => allow,
        _ => false,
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

fn wire_size(size: ember_platform::types::PtySize) -> wire::PtySize {
    wire::PtySize { rows: size.rows.into(), cols: size.cols.into() }
}

/// Each resize of this terminal resizes the server's PTY.
async fn forward_resizes(inputs: mpsc::Sender<Input>, mut resizes: console::Resizes) {
    loop {
        let size = resizes.next().await;
        if inputs.send(exec(exec_input::Kind::Resize(wire_size(size)))).await.is_err() {
            return;
        }
    }
}

/// An interrupt signals the server process (in raw mode Ctrl-C is a key the server's PTY turns
/// into the signal, so this comes only without a terminal); a hangup or terminate cancels the
/// call, which kills the server process.
#[cfg(unix)]
async fn forward_signals(inputs: mpsc::Sender<Input>) {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut int), Ok(mut term), Ok(mut hup)) =
        (signal(SignalKind::interrupt()), signal(SignalKind::terminate()), signal(SignalKind::hangup()))
    else {
        return;
    };
    loop {
        let frame = tokio::select! {
            _ = int.recv() => exec(exec_input::Kind::Kill(ember_platform::exec::SIGINT)),
            _ = term.recv() => Input { kind: Some(input::Kind::Cancel(Cancel {})) },
            _ = hup.recv() => Input { kind: Some(input::Kind::Cancel(Cancel {})) },
        };
        if inputs.send(frame).await.is_err() {
            return;
        }
    }
}

/// Ctrl-C without raw mode signals the server process; closing the console window cancels the
/// call, which kills the server process.
#[cfg(windows)]
async fn forward_signals(inputs: mpsc::Sender<Input>) {
    use tokio::signal::windows::{ctrl_c, ctrl_close};
    let (Ok(mut int), Ok(mut close)) = (ctrl_c(), ctrl_close()) else {
        return;
    };
    loop {
        let frame = tokio::select! {
            _ = int.recv() => exec(exec_input::Kind::Kill(ember_platform::exec::SIGINT)),
            _ = close.recv() => Input { kind: Some(input::Kind::Cancel(Cancel {})) },
        };
        if inputs.send(frame).await.is_err() {
            return;
        }
    }
}

/// What the shim sends first on its connection: the call.
pub async fn shim_hello<W: AsyncWrite + Unpin>(writer: &mut W, call: ServerCliCall) -> io::Result<()> {
    let work = Work { kind: Some(wire::work::Kind::ServerCli(call)), context: None, encoding: Encoding::None as i32 };
    wire::write_frame(writer, &work).await.map_err(io::Error::other)
}

/// The exit code a shim ends with for an answer that is not an exit status: 126 when access
/// refused the call, 127 when the server does not have the command, 1 otherwise (the shell's
/// conventions for "not permitted" and "not found").
pub fn refusal_exit_code(output: &Output) -> i32 {
    match &output.kind {
        Some(wire::output::Kind::Refused(refused)) => match refused.code() {
            RefusalCode::AccessDenied => 126,
            RefusalCode::NotFound => 127,
            _ => 1,
        },
        _ => 1,
    }
}
