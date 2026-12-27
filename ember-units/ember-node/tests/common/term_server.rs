//! A test node whose terminals are real core keepers (SPEC FR-P9) in its own fixture home,
//! reached as terminal work (SPEC FR-X9b) over the in-memory transport, as the server reaches it.

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::Dialer;
use ember_network::work::client::WorkClient;
use ember_network::Network;
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::term::model::TermListQuery;
use ember_node::term::Terms;
use ember_platform::exec::SIGKILL;
use tokio::task::JoinHandle;

pub use ember_platform::test_support::CoreKeepers;

pub struct TermServer {
    node: Node,
    server: JoinHandle<()>,
    _net: MemNetwork,
}

impl TermServer {
    /// A node whose `darkpyonix` is `keepers'`, serving work to the returned client only.
    pub async fn start(config: NodeConfig, keepers: &CoreKeepers) -> (WorkClient, Self) {
        Self::start_with(config, keepers.bin()).await
    }

    /// [`TermServer::start`] with the `darkpyonix` given.
    pub async fn start_with(config: NodeConfig, darkpyonix: &std::path::Path) -> (WorkClient, Self) {
        let node = Node::new(config).unwrap().with_darkpyonix_bin(darkpyonix);
        let net = MemNetwork::new();
        let (node_t, server_t) = (Network::in_memory(&net), net.transport());
        node_t.gate().allow(server_t.peer_id());
        let server = tokio::spawn(ember_node::work::serve(&node_t, node.clone()).unwrap());
        let client = WorkClient::new(Dialer::new(server_t), node_t.peer_id());
        (client, Self { node, server, _net: net })
    }

    pub fn terms(&self) -> &Terms {
        self.node.terms()
    }
}

impl Drop for TermServer {
    fn drop(&mut self) {
        self.server.abort();
        let terms = self.terms();
        // A unit of work may already have queued a blocking create. Close that path before listing.
        terms.set_max_running(0);
        for term in terms.list(&TermListQuery::default()) {
            if let Some(session) = terms.get(&term.id) {
                session.kill(Some(SIGKILL));
            }
        }
        // The keepers themselves are ended by the fixture's `CoreKeepers`.
    }
}
