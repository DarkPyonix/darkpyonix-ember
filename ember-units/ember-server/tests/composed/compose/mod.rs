//! This machine's node composed into a test server exactly as the server binary composes it
//! (`src/main/local_node.rs`, SPEC FR-D1 the one exception), with a probe of where it listens.
#![allow(dead_code)]

#[path = "../../../src/main/local_node.rs"]
pub mod local_node;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use ember_server::computers::{Computers, LocalComputer};

pub use local_node::LocalNodeOptions;

fn addrs() -> &'static Mutex<HashMap<usize, SocketAddr>> {
    static ADDRS: OnceLock<Mutex<HashMap<usize, SocketAddr>>> = OnceLock::new();
    ADDRS.get_or_init(Mutex::default)
}

fn key(c: &Computers) -> usize {
    c as *const Computers as usize
}

/// `c` with this machine's node handed to it, started on first use with `opts`.
pub fn composed(c: Arc<Computers>, opts: LocalNodeOptions) -> Arc<Computers> {
    composed_with(c, opts, |config| ember_node::api::Node::new(config))
}

/// [`composed`] whose node makes its terminals with `keepers` (SPEC FR-P9).
pub fn composed_with_keepers(c: Arc<Computers>, opts: LocalNodeOptions, keepers: &ember_platform::test_support::CoreKeepers) -> Arc<Computers> {
    let bin = keepers.bin().to_path_buf();
    composed_with(c, opts, move |config| Ok(ember_node::api::Node::new(config)?.with_darkpyonix_bin(bin.clone())))
}

/// [`composed`] with the node built by `make` (for example with a fixed DarkPyonix manager).
pub fn composed_with(
    c: Arc<Computers>,
    opts: LocalNodeOptions,
    make: impl Fn(ember_node::config::NodeConfig) -> anyhow::Result<ember_node::api::Node> + Send + Sync + 'static,
) -> Arc<Computers> {
    let k = key(&c);
    addrs().lock().unwrap().remove(&k);
    c.set_local_start(Arc::new(move || {
        let node = local_node::LocalNode::start_node(&opts, &make)?;
        addrs().lock().unwrap().insert(k, node.addr);
        let node: Arc<dyn LocalComputer> = Arc::new(node);
        Ok(node)
    }));
    c
}

/// Where `c`'s local node listens; `None` while it has not started.
pub fn local_addr(c: &Computers) -> Option<SocketAddr> {
    addrs().lock().unwrap().get(&key(c)).copied()
}
