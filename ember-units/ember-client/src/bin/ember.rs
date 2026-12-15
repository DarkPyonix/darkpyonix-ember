//! The CLI endpoint (INTENT D58, SPEC `FR-D5`). Everything is in `ember_client::cli`.

fn main() {
    std::process::exit(ember_client::cli::main_with_process());
}
