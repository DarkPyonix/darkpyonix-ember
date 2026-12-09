//! `ember-server-cli`: the shim of a CLI registered on ember-server (SPEC `FR-X8`), as
//! [`ember_node::server_cli::shim`] describes it.

fn main() {
    ember_node::server_cli::shim::main()
}
