//! This machine's node composed into a test server exactly as the server binary composes it
//! (`src/main/local_node.rs`, SPEC FR-D1 the one exception), with a count of its starts.
#![allow(dead_code)]

#[path = "../../../src/main/local_node.rs"]
pub mod local_node;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ember_server::computers::{Computers, LocalComputer};

pub use local_node::LocalNodeOptions;

fn starts() -> &'static Mutex<HashMap<usize, usize>> {
    static STARTS: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();
    STARTS.get_or_init(Mutex::default)
}

fn key(c: &Computers) -> usize {
    c as *const Computers as usize
}

/// `c` with this machine's node handed to it, started on first use with `opts`.
pub fn composed(c: Arc<Computers>, opts: LocalNodeOptions) -> Arc<Computers> {
    composed_with(c, opts, ember_node::api::Node::new)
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
    starts().lock().unwrap().remove(&k);
    c.set_local_start(Arc::new(move |calls| {
        let node = local_node::LocalNode::start_node(&opts, calls, &make)?;
        *starts().lock().unwrap().entry(k).or_default() += 1;
        let node: Arc<dyn LocalComputer> = Arc::new(node);
        Ok(node)
    }));
    c
}

/// How many times `c`'s local node started (0 before its first use).
pub fn local_starts(c: &Computers) -> usize {
    starts().lock().unwrap().get(&key(c)).copied().unwrap_or(0)
}
