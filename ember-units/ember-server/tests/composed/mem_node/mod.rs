//! A server and real ember nodes on the in-memory transport (SPEC FR-X9h): every computer in
//! these tests is registered by its peer id and reached through the server's dialer, never by an
//! HTTP URL: a node serves only work (FR-X9a).
#![allow(dead_code)]

use std::future::Future;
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

    /// Serves `node`'s work wire on a new transport of this network that admits only this server.
    pub fn serve(&self, node: Node) -> MemNode {
        let transport = self.net.transport();
        let gate = PeerGate::allow_list([self.st.transport.peer_id()]);
        tokio::spawn(ember_node::work::serve(&transport, node, gate.clone()).unwrap());
        let addr = PeerAddr::new(transport.peer_id());
        self.served.lock().unwrap().push(transport.clone());
        MemNode { transport, gate, addr }
    }

    /// Serves one Git work fixture on the same framed protocol as a node.
    pub fn serve_git<F, Fut>(&self, answer: F) -> MemNode
    where
        F: Fn(ember_network::work::GitStart, Option<ember_network::work::WorkContext>, serde_json::Value) -> Fut
            + Send + Sync + 'static,
        Fut: Future<Output = ember_network::work::GitReply> + Send + 'static,
    {
        use ember_network::work as wire;
        use tokio::io::AsyncWriteExt;

        let transport = self.net.transport();
        let gate = PeerGate::allow_list([self.st.transport.peer_id()]);
        gate.attach(&transport);
        let mut listener = transport.listen(wire::SERVICE).unwrap();
        let admit = gate.clone();
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Some(connection) = listener.accept().await {
                let Some(connection) = admit.admit(connection) else { continue };
                let answer = answer.clone();
                tokio::spawn(async move {
                    while let Ok(stream) = connection.accept_bi().await {
                        let answer = answer.clone();
                        tokio::spawn(async move {
                            let (mut send, mut recv) = stream.into_split();
                            let work = wire::read_frame::<_, wire::Work>(&mut recv).await.unwrap().unwrap();
                            let kind = wire::work_kind(&work).unwrap().clone();
                            let compression = wire::compression(&work, &kind).unwrap();
                            let mut writer = wire::FrameWriter::new(compression).unwrap();
                            match kind {
                                wire::work::Kind::Describe(_) => {
                                    let description = wire::NodeDescription {
                                        versions: vec![wire::VERSION.into()],
                                        ..Default::default()
                                    };
                                    let output = wire::Output { kind: Some(wire::output::Kind::Description(description)) };
                                    writer.write(&mut send, &output).await.unwrap();
                                }
                                wire::work::Kind::Git(start) => {
                                    let mut reader = wire::FrameReader::new(compression).unwrap();
                                    let mut bytes = Vec::new();
                                    loop {
                                        let input = reader.read::<_, wire::Input>(&mut recv).await.unwrap().unwrap();
                                        let Some(wire::input::Kind::Git(chunk)) = input.kind else { panic!("expected Git arguments") };
                                        if wire::git::append_chunk(&mut bytes, chunk, wire::git::MAX_REQUEST).unwrap() {
                                            break;
                                        }
                                    }
                                    let mut body = wire::git::into_object(wire::git::decode_arguments(&bytes).unwrap()).unwrap();
                                    body.insert("repo".into(), serde_json::Value::String(start.repo.clone()));
                                    let reply = answer(start, work.context, serde_json::Value::Object(body)).await;
                                    for chunk in wire::git::payload_chunks(&wire::git::encode_reply(reply)) {
                                        let output = wire::Output { kind: Some(wire::output::Kind::Git(chunk)) };
                                        if writer.write(&mut send, &output).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                                other => panic!("unexpected work {other:?}"),
                            }
                            let _ = send.shutdown().await;
                        });
                    }
                });
            }
        });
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

    /// A stand-in node that answers only `Describe` (its health, FR-X10a), calling `on_describe`
    /// each time, on a new transport of this network that admits only this server.
    pub fn serve_describe(&self, on_describe: impl Fn() + Send + Sync + 'static) -> MemNode {
        use ember_network::work as wire;
        use tokio::io::AsyncWriteExt;

        let transport = self.net.transport();
        let gate = PeerGate::allow_list([self.st.transport.peer_id()]);
        gate.attach(&transport);
        let mut listener = transport.listen(wire::SERVICE).unwrap();
        let admit = gate.clone();
        let on_describe = Arc::new(on_describe);
        tokio::spawn(async move {
            while let Some(connection) = listener.accept().await {
                let Some(connection) = admit.admit(connection) else { continue };
                let on_describe = on_describe.clone();
                tokio::spawn(async move {
                    while let Ok(stream) = connection.accept_bi().await {
                        let (mut send, mut recv) = stream.into_split();
                        let work = wire::read_frame::<_, wire::Work>(&mut recv).await.unwrap().unwrap();
                        let kind = wire::work_kind(&work).unwrap().clone();
                        let wire::work::Kind::Describe(_) = kind else { panic!("unexpected work {kind:?}") };
                        on_describe();
                        let compression = wire::compression(&work, &kind).unwrap();
                        let mut writer = wire::FrameWriter::new(compression).unwrap();
                        let description = wire::NodeDescription {
                            versions: vec![wire::VERSION.into()],
                            node_version: "test".into(),
                            ..Default::default()
                        };
                        let output = wire::Output { kind: Some(wire::output::Kind::Description(description)) };
                        writer.write(&mut send, &output).await.unwrap();
                        let _ = send.shutdown().await;
                    }
                });
            }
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

pub fn git_reply(status: u16, value: serde_json::Value) -> ember_network::work::GitReply {
    use ember_network::work::{git, git_reply::Result, Done, GitFailure, GitFailureCode, GitReply};
    let result = match status {
        200 => Result::Value(git::from_json(value)),
        204 => Result::Done(Done {}),
        error => {
            let code = match error {
                404 => GitFailureCode::NotFound,
                409 => GitFailureCode::Conflict,
                500 => GitFailureCode::Internal,
                504 => GitFailureCode::Timeout,
                _ => panic!("unsupported test response status {error}"),
            };
            Result::Failure(GitFailure {
                code: code as i32,
                message: value["error"].as_str().unwrap_or_default().into(),
            })
        }
    };
    GitReply { result: Some(result) }
}
