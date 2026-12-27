//! The one type a unit reaches the network through (SPEC `FR-D2`).
//!
//! A [`Network`] holds a unit's transport, its outgoing connections, its admission gate and its
//! use of the hub. Only a binary's entry starts one ([`Network::start`]); a unit is given it, so
//! a unit's tests give it an in-memory one ([`Network::in_memory`]).
//!
//! The gate cannot be skipped: [`Network::listen`] returns connections of admitted peers only,
//! and a new network admits nobody until the unit names its peers through [`Network::gate`].

#[cfg(feature = "letify")]
use std::net::SocketAddr;
#[cfg(feature = "hub")]
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(feature = "hub")]
use crate::hub::{active_registration, AddressRecord, HubConfig, Registration, RegistrationStore};
use crate::transport::mem::MemNetwork;
#[cfg(feature = "http")]
use crate::transport::http::HttpListener;
use crate::transport::{BiStream, Connection, Dialer, IncomingStreams, Listener, PeerAddr, PeerGate, PeerId, PowerState, Result, SecretKey, Transport};
#[cfg(feature = "hub")]
use crate::transport::HubDirectory;
#[cfg(any(feature = "letify", feature = "hub"))]
use crate::transport::RelayConfig;
#[cfg(feature = "letify")]
use crate::transport::{LetifyConfig, TransportConfig, RELAY_URL_ENV};

/// What a binary starts its [`Network`] with.
#[cfg(feature = "letify")]
#[derive(Clone, Debug)]
pub struct NetworkConfig {
    /// This device's identity.
    pub key: SecretKey,
    /// The address to listen on. `None`: every interface, a random port.
    pub listen: Option<SocketAddr>,
    /// The configured relay. It wins over every relay the hub knows.
    pub relay: Option<RelayConfig>,
    /// The backend's settings.
    pub letify: LetifyConfig,
    /// The hub this device uses. `None`: no hub.
    #[cfg(feature = "hub")]
    pub hub: Option<HubEnrolment>,
}

#[cfg(feature = "letify")]
impl NetworkConfig {
    pub fn new(key: SecretKey) -> Self {
        Self {
            key,
            listen: None,
            relay: None,
            letify: LetifyConfig::default(),
            #[cfg(feature = "hub")]
            hub: None,
        }
    }

    /// Like [`NetworkConfig::new`], with the relay from `EMBER_RELAY_URL` and the backend's
    /// settings from `EMBER_LETIFY_*`.
    pub fn from_env(key: SecretKey) -> Self {
        Self {
            relay: std::env::var_os(RELAY_URL_ENV).is_some().then(RelayConfig::from_env),
            letify: LetifyConfig::from_env(),
            ..Self::new(key)
        }
    }

    /// The transport to bind: the hub, if there is one, is asked for its directory and relays and
    /// left in `hub` as it described itself.
    async fn transport(&mut self) -> Result<TransportConfig> {
        let mut config = TransportConfig::new(self.key.clone()).letify(self.letify.clone());
        config.bind_addr = self.listen;
        #[cfg(feature = "hub")]
        if let Some(enrolment) = &mut self.hub {
            let (hub, directory, relay) = enrolment.discover(self.relay.as_ref()).await?;
            enrolment.hub = hub;
            return Ok(config.relay(relay).hub(directory));
        }
        Ok(config.relay(self.relay.clone().unwrap_or_default()))
    }
}

/// How a device uses the hub (SPEC `FR-N2`). The unit keeps the registration and knows its
/// main server; the driver turns them into a directory and a relay.
#[cfg(feature = "hub")]
#[derive(Clone, Debug)]
pub struct HubEnrolment {
    pub hub: HubConfig,
    /// The device's registration. `None`: the hub is used without an account, so peers are not
    /// resolved through it.
    pub registration: Option<Arc<dyn RegistrationStore>>,
    /// The main server this device belongs to, whose own relay comes before the hub's.
    pub main_server: Option<PeerId>,
}

#[cfg(feature = "hub")]
impl HubEnrolment {
    /// The hub as it describes itself now, with the directory and the relay to use. The relay order: `configured`, the `letify://`
    /// relay in the main server's record, the hub's own list. A hub that does not answer leaves
    /// the derived directory.
    async fn discover(&self, configured: Option<&RelayConfig>) -> Result<(HubConfig, HubDirectory, RelayConfig)> {
        let registration = match &self.registration {
            Some(store) => active_registration(store.as_ref()).await?,
            None => None,
        };
        let hub = self.hub.clone().discover().await;
        let record = match (&registration, &self.main_server) {
            (Some(registration), Some(server)) => server_record(registration, server).await,
            _ => None,
        };
        let relay = configured.cloned().unwrap_or_else(|| hub.advertised_relay(record.as_ref()));
        // The resolver URL carries the resolve token, never the device token (NFR-H2).
        let (resolve, device) = match &registration {
            Some(r) => (r.directory_token(), r.active_token()),
            None => (None, None),
        };
        let directory = hub.directory_with_watch(resolve, device);
        Ok((hub, directory, relay))
    }
}

/// The main server's address record on the hub. `None` when the hub has none (logged).
#[cfg(feature = "hub")]
async fn server_record(registration: &Registration, server: &PeerId) -> Option<AddressRecord> {
    match registration.client().addresses(server).await {
        Ok(record) => Some(record),
        Err(e) => {
            tracing::info!("no record of the main server {server} on the hub ({e}); using the hub's relays");
            None
        }
    }
}

/// A unit's connection to the network. Cheap to clone; clones share everything.
#[derive(Clone, Debug)]
pub struct Network {
    transport: Transport,
    dialer: Dialer,
    gate: PeerGate,
    /// [`NetworkConfig::relay`], which still wins when the device joins a hub later.
    #[cfg(feature = "hub")]
    relay: Option<RelayConfig>,
    /// The hub in use, as it described itself when it was last asked.
    #[cfg(feature = "hub")]
    hub: Arc<Mutex<Option<HubConfig>>>,
}

impl Network {
    /// Asks the hub and binds the real transport. Only a binary's entry calls it.
    #[cfg(feature = "letify")]
    pub async fn start(mut config: NetworkConfig) -> Result<Self> {
        let network = Self::over(Transport::bind(config.transport().await?).await?);
        #[cfg(feature = "hub")]
        let network = Self { relay: config.relay, hub: Arc::new(Mutex::new(config.hub.map(|h| h.hub))), ..network };
        Ok(network)
    }

    /// A device of an in-memory network, with a random identity.
    pub fn in_memory(net: &MemNetwork) -> Self {
        Self::over(net.transport())
    }

    /// A device of an in-memory network, with the identity `key`.
    pub fn in_memory_with_key(net: &MemNetwork, key: SecretKey) -> Self {
        Self::over(net.transport_with_key(key))
    }

    fn over(transport: Transport) -> Self {
        let gate = PeerGate::allow_list([]);
        // A backend that enforces admission below the gate is told about every allow and revoke.
        gate.attach(&transport);
        Self {
            dialer: Dialer::new(transport.clone()),
            transport,
            gate,
            #[cfg(feature = "hub")]
            relay: None,
            #[cfg(feature = "hub")]
            hub: Arc::default(),
        }
    }

    pub fn peer_id(&self) -> PeerId {
        self.transport.peer_id()
    }

    /// Our reachable address now, to share out of band.
    pub fn local_addr(&self) -> PeerAddr {
        self.transport.local_addr()
    }

    /// Who may connect. The unit feeds it from its own list of peers.
    pub fn gate(&self) -> &PeerGate {
        &self.gate
    }

    /// Starts accepting admitted peers for `service`. Dropping the listener stops accepting.
    pub fn listen(&self, service: &str) -> Result<AdmittedListener> {
        Ok(AdmittedListener { listener: self.transport.listen(service)?, gate: self.gate.clone() })
    }

    /// Opens a stream to `peer` for `service`, on the connection already open to it if any.
    pub async fn open(&self, peer: &PeerAddr, service: &str) -> Result<BiStream> {
        self.dialer.open_bi(peer, service).await
    }

    /// The connection to `peer` for `service`: the one already open, or a new one. For its path
    /// ([`Connection::path_state`]) and its end; [`Network::open`] opens streams on it.
    pub async fn connection(&self, peer: &PeerAddr, service: &str) -> Result<Connection> {
        self.dialer.connection(peer, service).await
    }

    /// Hands every stream a peer opens on a connection this device opened for `service` to
    /// `handler`, on the connections open now and on every later one.
    pub fn accept_incoming(&self, service: &str, handler: IncomingStreams) {
        self.dialer.accept_incoming(service, handler);
    }

    /// Adds a peer this device opens connections to: its addresses are used as hints, and when
    /// this device is the relay, the peer may use it. It does not admit the peer ([`Network::gate`]).
    pub fn add_peer(&self, peer: &PeerAddr) {
        self.transport.allow_peer(peer.peer);
        self.hint(peer);
    }

    /// Uses the addresses in `peer` as hints the next time it is reached.
    pub fn hint(&self, peer: &PeerAddr) {
        if !peer.is_empty() {
            self.transport.add_peer_addr(peer.clone());
        }
    }

    /// Undoes [`Network::add_peer`] and closes the connections opened to the peer.
    pub fn remove_peer(&self, peer: &PeerId) {
        self.dialer.disconnect(peer);
        self.transport.revoke_peer(*peer);
    }

    /// The work client of the node at `addr`, over this network.
    #[cfg(feature = "work")]
    pub fn work(&self, addr: impl Into<PeerAddr>) -> crate::work::client::WorkClient {
        crate::work::client::WorkClient::new(self.dialer.clone(), addr)
    }

    /// Waits until the relay is reached. `false` on timeout or without a relay.
    pub async fn wait_online(&self, timeout: Duration) -> bool {
        self.transport.wait_online(timeout).await
    }

    /// The app went to the background, came back, or the device saves power: a backend that keeps a
    /// session alive slows its keepalives.
    pub fn set_power_state(&self, state: PowerState) {
        self.transport.set_power_state(state);
    }

    /// Re-establishes the paths now, after the app returned to the foreground or the device's
    /// network changed. Open connections survive.
    pub fn resume_now(&self) {
        self.transport.resume_now();
    }

    /// Uses the hub from now on, e.g. right after the device registered.
    #[cfg(feature = "hub")]
    pub async fn join_hub(&self, hub: &HubEnrolment) -> Result<()> {
        let (config, directory, relay) = hub.discover(self.relay.as_ref()).await?;
        *self.hub.lock().unwrap() = Some(config);
        self.transport.enable_hub(directory)?;
        self.transport.set_relays(relay).await
    }

    /// The hub in use, as it described itself when it was last asked. `None`: no hub is used.
    #[cfg(feature = "hub")]
    pub fn hub(&self) -> Option<HubConfig> {
        self.hub.lock().unwrap().clone()
    }

    /// Stops resolving peers through the hub, after it removed this device.
    #[cfg(feature = "hub")]
    pub fn leave_hub(&self) {
        self.transport.set_directory_token(None);
    }

    /// Closes every connection and stops.
    pub async fn close(&self) {
        self.transport.close().await;
    }
}

/// Accepts connections for one service from the peers the network's gate admits.
#[derive(Debug)]
pub struct AdmittedListener {
    listener: Listener,
    gate: PeerGate,
}

impl AdmittedListener {
    /// The next admitted connection, or `None` once the network is closed. A connection from any
    /// other peer is closed here, before anything is read from it.
    pub async fn accept(&mut self) -> Option<Connection> {
        loop {
            let conn = self.listener.accept().await?;
            if let Some(conn) = self.gate.admit(conn) {
                return Some(conn);
            }
        }
    }

    /// Serves HTTP: every stream an admitted peer opens is one HTTP connection for `axum::serve`.
    #[cfg(feature = "http")]
    pub fn into_http(self) -> HttpListener {
        HttpListener::with_gate(self.listener, self.gate)
    }
}

#[cfg(all(test, feature = "fake", feature = "letify"))]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::hub::fake::FakeHub;
    use crate::hub::{now_secs, RegistrationFile, Role};

    const HUB_RELAY: &str = "https://relay.example.net";

    /// A device registered at `fake`, as its registration file holds it.
    fn registered(fake: &FakeHub, dir: &std::path::Path, key: &SecretKey, resolve: Option<String>) -> RegistrationFile {
        let token = fake.register(key.peer_id(), "node", Role::Computer);
        let file = RegistrationFile::in_dir(dir);
        file.save(&Registration {
            hub_url: fake.url().to_string(),
            device: fake.devices().into_iter().find(|d| d.endpoint_id == key.peer_id()).unwrap(),
            device_token: token,
            resolve_token: resolve,
            registered_at: now_secs(),
            revoked_at: None,
        })
        .unwrap();
        file
    }

    fn enrolment(fake: &FakeHub, registration: Option<RegistrationFile>) -> HubEnrolment {
        HubEnrolment {
            hub: HubConfig::new(fake.url()),
            registration: registration.map(|file| Arc::new(file) as Arc<dyn RegistrationStore>),
            main_server: None,
        }
    }

    /// FR-D2: without a hub, the network uses the configured relay and address and nothing else.
    #[tokio::test]
    async fn fr_d2_without_a_hub_the_configured_relay_and_address_are_used() {
        let relay = RelayConfig::Custom(vec!["letify://configured".into()]);
        let mut config = NetworkConfig::new(SecretKey::generate());
        config.relay = Some(relay.clone());
        config.listen = Some("127.0.0.1:7445".parse().unwrap());
        let transport = config.transport().await.unwrap();
        assert_eq!(transport.relay, relay);
        assert_eq!(transport.bind_addr, Some("127.0.0.1:7445".parse().unwrap()));
        assert!(transport.hub.is_none());

        let mut plain = NetworkConfig::new(SecretKey::generate());
        let plain = plain.transport().await.unwrap();
        assert_eq!(plain.relay, RelayConfig::Default);
    }

    /// FR-D2, FR-N2: a registered device resolves with the read-only token, never the device
    /// token, and a registration from before those tokens gets one, which is stored.
    #[tokio::test]
    async fn fr_d2_a_registered_device_resolves_with_the_resolve_token() {
        let fake = FakeHub::start().await;
        let dir = tempfile::tempdir().unwrap();
        let key = SecretKey::generate();
        let file = registered(&fake, dir.path(), &key, None);
        fake.set_config_relays(vec![HUB_RELAY.into()]);

        let mut config = NetworkConfig::new(key.clone());
        config.hub = Some(enrolment(&fake, Some(file.clone())));
        let transport = config.transport().await.unwrap();
        let directory = transport.hub.expect("the hub's directory");
        assert_eq!(directory.pkarr_url, format!("{}/pkarr", fake.url()));
        let token = directory.token.clone().expect("a resolve token was fetched");
        assert_eq!(Some(&token), fake.resolve_token(&key.peer_id()).as_ref());
        let stored = file.load().unwrap().unwrap();
        assert_eq!(stored.resolve_token.as_ref(), Some(&token), "and stored");
        assert_ne!(token, stored.device_token);
        assert!(directory.watch.is_some_and(|w| w.max_keys == 32), "the hub's batched watch is used");
        assert_eq!(transport.relay, RelayConfig::Custom(vec![HUB_RELAY.into()]));
        assert_eq!(config.hub.unwrap().hub.relay_urls(), vec![HUB_RELAY], "the hub is kept as it described itself");

        // A hub that serves no configuration leaves the derived directory and no relay.
        fake.set_config_enabled(false);
        let (_, directory, relay) = enrolment(&fake, Some(file)).discover(None).await.unwrap();
        assert_eq!(directory.pkarr_url, format!("{}/pkarr", fake.url()));
        assert_eq!(directory.watch, None, "without it, mailboxes are polled");
        assert_eq!(relay, RelayConfig::Default);
    }

    /// FR-D2, FR-N2: a device the hub removed uses neither of its tokens.
    #[tokio::test]
    async fn fr_d2_a_removed_device_uses_no_token() {
        let fake = FakeHub::start().await;
        let dir = tempfile::tempdir().unwrap();
        let file = registered(&fake, dir.path(), &SecretKey::generate(), Some("dpr_old".into()));
        file.mark_revoked().unwrap();
        let (_, directory, _) = enrolment(&fake, Some(file)).discover(None).await.unwrap();
        assert_eq!((directory.token, directory.watch), (None, None));
    }

    /// FR-D2, FR-N2: the hub says that it removed the device while a resolve token is fetched. That
    /// is recorded, and neither token is used.
    #[tokio::test]
    async fn fr_d2_a_removal_seen_while_fetching_a_token_is_recorded() {
        let fake = FakeHub::start().await;
        let dir = tempfile::tempdir().unwrap();
        let key = SecretKey::generate();
        let file = registered(&fake, dir.path(), &key, None);
        assert!(fake.remove(&key.peer_id()));
        let (_, directory, _) = enrolment(&fake, Some(file.clone())).discover(None).await.unwrap();
        assert_eq!((directory.token, directory.watch), (None, None));
        assert!(file.load().unwrap().unwrap().is_revoked());
    }

    /// FR-D2, INTENT D36 (#1402): the configured relay, then the main server's own relay from its
    /// record on the hub, then the hub's list.
    #[tokio::test(flavor = "multi_thread")]
    async fn fr_d2_relay_order_is_configured_then_main_server_then_hub() {
        let fake = FakeHub::start().await;
        fake.set_config_relays(vec![HUB_RELAY.into()]);

        // The main server runs the relay role and publishes its record to the hub.
        let server_key = SecretKey::generate();
        fake.register(server_key.peer_id(), "server", Role::MainServer);
        let hub = HubConfig::new(fake.url());
        let server = Transport::bind(
            TransportConfig::new(server_key.clone())
                .hub(hub.directory(fake.resolve_token(&server_key.peer_id())))
                .bind_addr("127.0.0.1:0".parse().unwrap())
                .letify(LetifyConfig { relay_listen: Some("127.0.0.1:0".parse().unwrap()), ..LetifyConfig::default() }),
        )
        .await
        .unwrap();
        let server_relay = server.local_addr().relays.first().cloned().expect("the relay role advertises a relay");

        let dir = tempfile::tempdir().unwrap();
        let file = registered(&fake, dir.path(), &SecretKey::generate(), None);
        let registration = active_registration(&file).await.unwrap().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !server_record(&registration, &server_key.peer_id())
            .await
            .is_some_and(|r| r.letify_relays() == vec![server_relay.clone()])
        {
            assert!(Instant::now() < deadline, "the server's record never named its relay");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let without_server = enrolment(&fake, Some(file));
        let with_server = HubEnrolment { main_server: Some(server_key.peer_id()), ..without_server.clone() };
        let configured = RelayConfig::Custom(vec!["letify://configured".into()]);
        assert_eq!(with_server.discover(Some(&configured)).await.unwrap().2, configured);
        assert_eq!(with_server.discover(None).await.unwrap().2, RelayConfig::Custom(vec![server_relay]));
        assert_eq!(without_server.discover(None).await.unwrap().2, RelayConfig::Custom(vec![HUB_RELAY.into()]));
        server.close().await;
    }
}
