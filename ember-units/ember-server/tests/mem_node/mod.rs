//! A server and real ember nodes on the in-memory transport (SPEC FR-X9h): every computer in
//! these tests is registered by its peer id and reached through the server's dialer, never by an
//! HTTP URL. A test that also talks to a node directly (bypassing the server) serves that node on
//! a TCP listener of its own as well; the server never uses it.
#![allow(dead_code)]

use std::sync::Arc;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerAddr, PeerGate, SecretKey, Transport};
use ember_node::api::Node;
use ember_server::computers::{self, Computers, Registry};
use ember_server::transport::ServerTransport;

/// One in-memory network with this test's server transport on it. It keeps every node transport
/// it served open for as long as it lives, so a test keeps the `MemNet` (not each `MemNode`).
pub struct MemNet {
    pub net: MemNetwork,
    pub st: ServerTransport,
    served: std::sync::Mutex<Vec<Transport>>,
}

impl Default for MemNet {
    fn default() -> Self {
        Self::new()
    }
}

impl MemNet {
    pub fn new() -> MemNet {
        let net = MemNetwork::new();
        let st = ServerTransport::new(net.transport());
        MemNet { net, st, served: std::sync::Mutex::new(Vec::new()) }
    }

    pub fn dialer(&self) -> Dialer {
        self.st.dialer.clone()
    }

    /// The server's own transport.
    pub fn server(&self) -> &Transport {
        &self.st.transport
    }

    /// The connector a server with this transport uses.
    pub fn connector(&self) -> computers::Connector {
        computers::connector(Some(self.dialer()))
    }

    /// `Computers` over `registry` that reach nodes through this server's dialer.
    pub fn computers(&self, registry: Registry) -> Arc<Computers> {
        Computers::with_transport(registry, self.connector(), None, Some(self.dialer()))
    }

    /// Serves `node`'s API (and its work wire) on a new transport of this network that admits
    /// only this server.
    pub fn serve(&self, node: Node) -> MemNode {
        let transport = self.net.transport();
        let gate = PeerGate::allow_list([self.st.transport.peer_id()]);
        tokio::spawn(ember_node::transport::serve(&transport, node.clone(), gate.clone()).unwrap());
        tokio::spawn(ember_node::work::serve(&transport, node, gate.clone()).unwrap());
        let addr = PeerAddr::new(transport.peer_id());
        self.served.lock().unwrap().push(transport.clone());
        MemNode { transport, gate, addr }
    }

    /// A new transport of this network that admits only this server, kept open as long as this
    /// `MemNet`, for a stand-in node that answers a service itself.
    pub fn stand_in(&self) -> MemNode {
        let transport = self.net.transport();
        let gate = PeerGate::allow_list([self.st.transport.peer_id()]);
        gate.attach(&transport);
        let addr = PeerAddr::new(transport.peer_id());
        self.served.lock().unwrap().push(transport.clone());
        MemNode { transport, gate, addr }
    }

    /// Serves `app` as a stand-in node API on [`ember_network::node_proto::NODE_SERVICE`] of a new
    /// transport of this network that admits only this server.
    pub fn serve_router(&self, app: axum::Router) -> MemNode {
        let transport = self.net.transport();
        let gate = PeerGate::allow_list([self.st.transport.peer_id()]);
        let listener = transport.listen(ember_network::node_proto::NODE_SERVICE).unwrap();
        gate.attach(&transport);
        let http = ember_network::transport::http::HttpListener::with_gate(listener, gate.clone());
        tokio::spawn(async move {
            let _ = axum::serve(http, app).await;
        });
        let addr = PeerAddr::new(transport.peer_id());
        self.served.lock().unwrap().push(transport.clone());
        MemNode { transport, gate, addr }
    }
}

/// A node served on the in-memory transport.
pub struct MemNode {
    pub transport: Transport,
    pub gate: PeerGate,
    /// What the server registers: the node's peer id.
    pub addr: PeerAddr,
}

/// The peer address of a computer no node answers for: registering it gives an unreachable
/// computer.
pub fn nobody() -> PeerAddr {
    PeerAddr::new(SecretKey::generate().peer_id())
}
