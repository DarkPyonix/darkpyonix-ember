//! A test node whose terminals are real core keepers (SPEC FR-P9) in its own fixture home.

use ember_network::node_proto::client::NodeClient;
use ember_network::node_proto::TermListQuery;
use ember_node::api::{self, Node};
use ember_node::config::NodeConfig;
use ember_node::term::Terms;
use ember_platform::exec::SIGKILL;
use tokio::task::JoinHandle;

pub use ember_platform::test_support::CoreKeepers;

pub struct TermServer {
    node: Node,
    server: JoinHandle<std::io::Result<()>>,
}

impl TermServer {
    /// A node on an ephemeral port whose `darkpyonix` is `keepers`'.
    pub async fn start(config: NodeConfig, token: &str, keepers: &CoreKeepers) -> (NodeClient, Self) {
        let node = Node::new(config).unwrap().with_darkpyonix_bin(keepers.bin());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let client = NodeClient::new(&base, token).unwrap();
        let server = tokio::spawn(api::serve(listener, node.clone()));
        (client, Self { node, server })
    }

    pub fn terms(&self) -> &Terms {
        self.node.terms()
    }
}

impl Drop for TermServer {
    fn drop(&mut self) {
        self.server.abort();
        let terms = self.terms();
        // A handler may already have queued a blocking create. Close that path before listing.
        terms.set_max_running(0);
        for term in terms.list(&TermListQuery::default()) {
            if let Some(session) = terms.get(&term.id) {
                session.kill(Some(SIGKILL));
            }
        }
        // The keepers themselves are ended by the fixture's `CoreKeepers`.
    }
}
