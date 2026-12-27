//! `ember-server-cli`: the shim of a CLI registered on this server, installed beside the server
//! binary for the node composed into it, as [`ember_network::work::server_cli`] describes it.

fn main() {
    ember_network::work::server_cli::main()
}
