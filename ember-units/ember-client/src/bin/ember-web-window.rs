//! The web screen window (feature `web-window`). Everything is in `ember_client::web_window`.

// A window application, not a console one, on Windows.
#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    ember_client::web_window::main()
}
