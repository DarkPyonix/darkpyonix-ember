//! `ember-server-cli`: the shim of a CLI registered on this server, installed beside the server
//! binary for the node composed into it, as [`ember_node::server_cli::shim`] describes it.

fn main() {
    ember_node::server_cli::shim::main()
}
