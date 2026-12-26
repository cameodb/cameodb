//! Custom Swarm Orchestrator & Event Loop for CameoDB Distributed Database
//!
//! This module implements the main orchestration logic for the custom libp2p swarm,
//! following the ANOTHER APPROACH architecture. It provides the entry point for
//! swarm initialization and manages the event loop processing.

pub mod behaviour;
mod transport;
pub mod utils;

use crate::config::ClusterConfig;
use anyhow::Result;
use behaviour::{DhtBehaviour, DhtBehaviourEvent};
use cluster::NodeIdentity;
use futures::StreamExt;
use libp2p::core::Endpoint;
use libp2p::core::Transport;
use libp2p::core::transport::upgrade::Version;
use libp2p::swarm::dial_opts::{DialOpts, PeerCondition};
use libp2p::swarm::{ConnectionId, NetworkBehaviour};
use libp2p::{
    Multiaddr, PeerId, SwarmBuilder, dns, identify,
    identity::Keypair,
    kad, noise,
    pnet::{PnetConfig, PreSharedKey},
    swarm::SwarmEvent,
    tcp, yamux,
};
use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::{select, sync::watch};
use tracing::{debug, info, warn};
use transport::FromNewPort;
use uuid::Uuid;

/// Concurrent substreams per peer connection: the most yamux 0.14 accepts at its default
/// 1 GiB connection window (256 KiB per stream).
const YAMUX_MAX_STREAMS: usize = 4096;

// Re-export key types for convenience
pub use utils::resolve_listen_address;

/// Result returned after the swarm runtime has been launched
#[derive(Debug)]
pub struct SwarmStartup {
    pub peer_id: PeerId,
    pub listen_addr: Multiaddr,
    pub bootstrap_peer_count: usize,
    pub runtime: SwarmRuntimeHandle,
    pub events: Option<UnboundedReceiver<CoordinatorEvent>>,
}

/// Events emitted from the swarm runtime to be forwarded to the coordinator actor.
#[derive(Debug)]
pub enum CoordinatorEvent {
    RoutingUpdated {
        #[allow(dead_code)]
        peer_id: String,
        #[allow(dead_code)]
        address_count: usize,
    },
    /// A connected peer introduced itself, so its actors can be looked up.
    PeerDiscovered { node_id: Uuid, address: String },
    /// The last connection to this peer closed.
    PeerLost { node_id: Uuid },
    DialFailed {
        peer_id: Option<String>,
        error: String,
    },
    /// A connection to this peer failed a liveness ping and was closed.
    PeerUnresponsive { peer_id: String, error: String },
}

/// Handle used to manage the background swarm runtime task
#[derive(Debug, Clone)]
pub struct SwarmRuntimeHandle {
    shutdown_tx: Option<watch::Sender<SwarmControl>>,
    cmd_tx: Option<UnboundedSender<SwarmCommand>>,
    runtime_join_handle: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl SwarmRuntimeHandle {
    fn new(
        shutdown_tx: watch::Sender<SwarmControl>,
        cmd_tx: UnboundedSender<SwarmCommand>,
        runtime_join_handle: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            shutdown_tx: Some(shutdown_tx),
            cmd_tx: Some(cmd_tx),
            runtime_join_handle: Arc::new(std::sync::Mutex::new(Some(runtime_join_handle))),
        }
    }

    fn inert() -> Self {
        Self {
            shutdown_tx: None,
            cmd_tx: None,
            runtime_join_handle: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Request a graceful shutdown of the swarm runtime task
    pub fn shutdown(&self) -> Result<()> {
        if let Some(tx) = &self.shutdown_tx {
            tx.send(SwarmControl::Shutdown)
                .map_err(|err| anyhow::anyhow!("failed to signal swarm shutdown: {}", err))?
        }
        Ok(())
    }

    /// Wait for the swarm runtime task to finish, with timeout.
    pub async fn wait_for_shutdown(&self, timeout: std::time::Duration) -> Result<()> {
        let handle = {
            let mut lock = self
                .runtime_join_handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            lock.take()
        };
        if let Some(handle) = handle {
            tokio::time::timeout(timeout, handle)
                .await
                .map_err(|_| anyhow::anyhow!("swarm runtime shutdown timed out"))?
                .map_err(|e| anyhow::anyhow!("swarm runtime task panicked: {}", e))?;
        }
        Ok(())
    }

    /// Returns true if the runtime task is still active
    pub fn is_running(&self) -> bool {
        self.shutdown_tx
            .as_ref()
            .map(|tx| !matches!(*tx.borrow(), SwarmControl::Shutdown))
            .unwrap_or(false)
    }

    /// Ask the swarm to redial the seeds if the node has no peer left.
    pub fn request_seed_redial(&self) -> Result<()> {
        if let Some(tx) = &self.cmd_tx {
            tx.send(SwarmCommand::RedialSeeds)
                .map_err(|_| anyhow::anyhow!("Swarm runtime channel closed"))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwarmControl {
    Run,
    Shutdown,
}

#[derive(Debug, Default)]
struct SwarmRuntimeMetrics {
    total_events: u64,
    behaviour_events: u64,
    kademlia_updates: u64,
    connections_established: u64,
    connections_closed: u64,
    bootstrapped: bool,
}

impl SwarmRuntimeMetrics {
    fn log_summary(&self) {
        info!(
            total_events = self.total_events,
            behaviour_events = self.behaviour_events,
            kademlia_updates = self.kademlia_updates,
            connections_established = self.connections_established,
            connections_closed = self.connections_closed,
            "Swarm runtime summary"
        );
    }
}

/// A peer this node is connected to.
struct MetPeer {
    /// Where it was met: the address of its first connection.
    address: String,
    /// Whether the coordinator has heard of it. Identify runs on every connection and again every
    /// five minutes, and each `PeerDiscovered` runs the whole exchange of shard maps.
    announced: bool,
}

/// The peers this node is connected to, until the last connection to each closes.
type PeerBook = HashMap<PeerId, MetPeer>;

/// The node behind a peer. Its UUID is derived from its key, as its peer id is.
fn node_of(peer: &PeerId) -> Uuid {
    NodeIdentity::uuid_of_peer(&peer.to_bytes())
}

/// Whether a seed address is this node's own listener: the same IP — written out, or what its
/// DNS name resolves to — **and** the same port.
///
/// The port is part of the answer. Two nodes on one host share every IP, and matching the IP
/// alone made each of them skip the other's address as its own, so neither ever dialed the other
/// and no cluster formed. A container has an IP of its own, which is why it never showed there.
fn is_own_address(seed: &Multiaddr, own: &Multiaddr) -> bool {
    use libp2p::multiaddr::Protocol;

    let endpoint = |addr: &Multiaddr| -> Vec<std::net::SocketAddr> {
        let mut host = None;
        let mut port = None;
        for protocol in addr.iter() {
            match protocol {
                Protocol::Ip4(ip) => host = Some(Err(IpAddr::V4(ip))),
                Protocol::Ip6(ip) => host = Some(Err(IpAddr::V6(ip))),
                Protocol::Dns(name) | Protocol::Dns4(name) | Protocol::Dns6(name) => {
                    host = Some(Ok(name.to_string()))
                }
                Protocol::Tcp(p) => port = Some(p),
                _ => {}
            }
        }
        match (host, port) {
            (Some(Err(ip)), Some(port)) => vec![std::net::SocketAddr::new(ip, port)],
            (Some(Ok(name)), Some(port)) => (name.as_str(), port)
                .to_socket_addrs()
                .map(Iterator::collect)
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    };

    let own = endpoint(own);
    endpoint(seed).iter().any(|seed| own.contains(seed))
}

fn select_preferred_address(addrs: &[Multiaddr]) -> Option<Multiaddr> {
    // Priority order: dns4 -> ip4 -> dns6 -> ip6 -> anything else
    if let Some(addr) = addrs
        .iter()
        .find(|a| a.to_string().starts_with("/dns4/"))
        .cloned()
    {
        return Some(addr);
    }
    if let Some(addr) = addrs
        .iter()
        .find(|a| a.to_string().starts_with("/ip4/"))
        .cloned()
    {
        return Some(addr);
    }
    if let Some(addr) = addrs
        .iter()
        .find(|a| a.to_string().starts_with("/dns6/"))
        .cloned()
    {
        return Some(addr);
    }
    if let Some(addr) = addrs
        .iter()
        .find(|a| a.to_string().starts_with("/ip6/"))
        .cloned()
    {
        return Some(addr);
    }
    addrs.first().cloned()
}

/// Initialize the distributed swarm for peer-to-peer communication
pub async fn init_distributed_swarm(
    config: &ClusterConfig,
    node_uuid: Uuid,
    keypair: Keypair,
    remote_message_size_bytes: usize,
    remote_timeout_secs: u64,
) -> Result<SwarmStartup> {
    if !config.enabled {
        info!("Cluster mode disabled, running in standalone single-node mode");
        return Ok(SwarmStartup {
            peer_id: PeerId::random(),
            listen_addr: "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
            bootstrap_peer_count: 0,
            runtime: SwarmRuntimeHandle::inert(),
            events: None,
        });
    }

    info!("Initializing distributed libp2p swarm");

    // Create production-ready swarm with Kademlia DHT
    let startup = create_production_swarm(
        config,
        node_uuid,
        keypair,
        remote_message_size_bytes,
        remote_timeout_secs,
    )
    .await?;

    info!("Production swarm initialized successfully");
    info!("   Peer ID: {}", startup.peer_id);
    info!("   Listen Address: {}", startup.listen_addr);
    info!("   Cluster Port: {} (from config)", config.cluster_port);
    info!("   Discovery: Kademlia DHT");
    info!("   Bootstrap Peers: {}", startup.bootstrap_peer_count);

    Ok(startup)
}

/// How a peer's host name is looked up: as the system does, with nothing kept from one dial to
/// the next.
///
/// Names are looked up when a peer is dialed, which is rare, and a peer that is gone from its
/// address is what most of those dials are for. With answers kept for as long as their records
/// say, ten minutes in Docker, a node left alone went on dialing where its seeds had been.
///
/// A system that names no server to ask still has its hosts file, and peers given by address need
/// neither.
fn name_lookup() -> (dns::ResolverConfig, dns::ResolverOpts) {
    let (config, mut options) = hickory_resolver::system_conf::read_system_conf()
        .unwrap_or_else(|error| {
            warn!(%error, "No name server is configured on this system; peers' host names are looked up in its hosts file alone");
            (
                dns::ResolverConfig::from_parts(None, Vec::new(), Vec::new()),
                dns::ResolverOpts::default(),
            )
        });
    options.positive_max_ttl = Some(Duration::ZERO);
    options.negative_max_ttl = Some(Duration::ZERO);
    (config, options)
}

/// The swarm of `behaviour` over TCP, encrypted with `psk` when the cluster has one; without one,
/// over QUIC as well, which cannot be wrapped in it.
fn build_swarm(
    keypair: Keypair,
    behaviour: DhtBehaviour,
    psk: Option<PreSharedKey>,
) -> Result<libp2p::Swarm<DhtBehaviour>> {
    // yamux 0.14 requires a connection's receive window (1 GiB, which libp2p-yamux 0.48 does
    // not let us raise) to hold 256 KiB per stream, so 4096 is the most it accepts: 8192, the
    // limit under yamux 0.12, panics when the connection is set up.
    let mut yamux_config = yamux::Config::default();
    yamux_config.set_max_num_streams(YAMUX_MAX_STREAMS);
    let tcp = FromNewPort(tcp::tokio::Transport::new(
        tcp::Config::default().nodelay(true),
    ));
    let (resolver, lookup) = name_lookup();
    let connections = |config: libp2p::swarm::Config| {
        config
            .with_idle_connection_timeout(IDLE_CONNECTION_TIMEOUT)
            .with_max_negotiating_inbound_streams(2048)
    };

    let builder = SwarmBuilder::with_existing_identity(keypair).with_tokio();
    Ok(match psk {
        Some(psk) => {
            let pnet_config = PnetConfig::new(psk);
            builder
                .with_other_transport(|kp| {
                    Ok(tcp
                        .and_then(move |socket, _| pnet_config.handshake(socket))
                        .upgrade(Version::V1Lazy)
                        .authenticate(noise::Config::new(kp)?)
                        .multiplex(yamux_config))
                })?
                .with_dns_config(resolver, lookup)
                .with_behaviour(|_key| Ok(behaviour))?
                .with_swarm_config(connections)
                .build()
        }
        None => builder
            .with_quic()
            .with_other_transport(|kp| {
                Ok(tcp
                    .upgrade(Version::V1Lazy)
                    .authenticate(noise::Config::new(kp)?)
                    .multiplex(yamux_config))
            })?
            .with_dns_config(resolver, lookup)
            .with_behaviour(|_key| Ok(behaviour))?
            .with_swarm_config(connections)
            .build(),
    })
}

/// Create a production-ready libp2p swarm with custom behaviour
async fn create_production_swarm(
    config: &ClusterConfig,
    node_uuid: Uuid,
    keypair: Keypair,
    remote_message_size_bytes: usize,
    remote_timeout_secs: u64,
) -> Result<SwarmStartup> {
    let peer_id = PeerId::from(keypair.public());

    info!("Node identity: {}", peer_id);

    // Get optimized listen address using configured bind + interfaces (fallback handled inside)
    let listen_addr = resolve_listen_address(
        &config.bind_address,
        &config.listen_addrs,
        config.cluster_port,
    )?;

    // Create custom network behaviour with production settings
    let behaviour = DhtBehaviour::new(
        peer_id,
        Some(libp2p::kad::Mode::Server), // Server mode for stable operation
        keypair.public(),
        remote_message_size_bytes,
        remote_timeout_secs,
    )?
    .with_ping(ping_config(config));

    info!("Created Kademlia DHT behaviour for peer discovery");

    let cluster_psk = config
        .load_psk()?
        .map(|cluster_psk| PreSharedKey::new(cluster_psk.bytes()));
    if let Some(psk) = &cluster_psk {
        info!(
            "Cluster PSK enabled — fingerprint: {} (QUIC disabled, TCP wrapped with XSalsa20)",
            psk.fingerprint()
        );
    }
    let mut swarm = build_swarm(keypair, behaviour, cluster_psk)?;

    // Initialize Kameo remote registry so remote actors can be registered/looked up.
    swarm.behaviour_mut().kameo.init_global();
    info!("Kameo remote actor registry initialized");

    // Publish node UUID to DHT for peer discovery
    if let Err(e) = swarm.behaviour_mut().publish_node_uuid(&peer_id, node_uuid) {
        warn!("Failed to publish node UUID to DHT: {}", e);
    }

    // Start listening on the optimized address
    listen(&mut swarm, listen_addr.clone()).await?;
    // Log all active listeners to show OS-resolved interfaces/ports (after potential port rebinding)
    for addr in swarm.listeners() {
        info!("   Active listener: {}", addr);
    }

    // Connect to seed nodes for DHT initialization
    let seed_addrs = convert_seed_nodes_to_multiaddrs(&config.seed_nodes);
    let mut connected_peers = 0;
    let mut dialable_seeds = Vec::new();

    info!(
        "Seed node configuration: {} nodes configured",
        config.seed_nodes.len()
    );
    for node in &config.seed_nodes {
        info!("   - Seed node: {}", node);
    }

    for addr in seed_addrs {
        // This node's own address in the seed list — every node can share one list.
        if swarm.listeners().any(|l| l == &addr) || is_own_address(&addr, &listen_addr) {
            info!("Skipping self-dial to local seed node: {}", addr);
            continue;
        }

        dialable_seeds.push(addr.clone());
        info!("Attempting to dial seed node: {}", addr);
        match swarm.dial(addr.clone()) {
            Ok(_) => {
                connected_peers += 1;
                info!("Successfully initiated dial to: {}", addr);
            }
            Err(e) => {
                warn!("Failed to dial seed node {}: {:?}", addr, e);
            }
        }
    }

    info!(
        "Seed node dial summary: {} successful, {} total",
        connected_peers,
        config.seed_nodes.len()
    );

    // Bootstrap is deferred to the swarm runtime and will trigger on first non-self peer connect.
    if connected_peers == 0 {
        info!("No seed nodes available - running in standalone mode");
    }

    // Start the swarm runtime task to process events
    let (event_tx, event_rx) = unbounded_channel();
    let (cmd_tx, cmd_rx) = unbounded_channel();
    let runtime = launch_swarm_runtime(swarm, event_tx, cmd_rx, cmd_tx.clone(), dialable_seeds);

    Ok(SwarmStartup {
        peer_id,
        listen_addr,
        bootstrap_peer_count: connected_peers,
        runtime,
        events: Some(event_rx),
    })
}

/// Listen on `address`, and return once the listener has its address.
///
/// `listen_on` only starts a listener; the address is known when the swarm has been driven. A node
/// that dialed before that could be connected first, and then told its peers through identify that
/// it had no address. They could not add it to their routing tables, so they did not find its
/// actors, and refused every write that needed them until identify ran again five minutes later.
async fn listen(swarm: &mut libp2p::Swarm<DhtBehaviour>, address: Multiaddr) -> Result<()> {
    swarm.listen_on(address.clone()).map_err(|err| {
        // Each layer of the transport repeats it.
        let cause = anyhow::Error::from(err).root_cause().to_string();
        anyhow::anyhow!("cannot listen for the other nodes on {address}: {cause}")
    })?;
    let ready = async {
        loop {
            match swarm.select_next_some().await {
                SwarmEvent::NewListenAddr { address, .. } => break Ok(address),
                SwarmEvent::ListenerClosed { reason, .. } => break Err(reason),
                event => debug!("Swarm event before the listener is ready: {:?}", event),
            }
        }
    };
    match tokio::time::timeout(LISTEN_ADDRESS_WAIT, ready).await {
        Ok(Ok(bound)) => info!("Swarm listening on: {}", bound),
        Ok(Err(reason)) => anyhow::bail!("the cluster listener on {address} closed: {reason:?}"),
        // An interface that comes up later is told to the peers when it does.
        Err(_) => warn!("The cluster listener on {address} has no address yet"),
    }
    Ok(())
}

/// Whether the identity file is already owner-only. A missing file reports `true` — there is
/// nothing to tighten, and the content check decides that case.
#[cfg(unix)]
fn identity_file_is_owner_only(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.permissions().mode() & 0o077 == 0,
        Err(_) => true,
    }
}

#[cfg(not(unix))]
fn identity_file_is_owner_only(_path: &Path) -> bool {
    true
}

/// The node's libp2p keypair and the identity derived from it, read from `node_identity.json`
/// under `storage_path`, and generated and saved on a first boot.
///
/// The node's UUID is derived from the key, and the persisted shard assignments, the ring and
/// every peer name the node by it. So a file that is there but cannot be read, or holds a key
/// that does not decode, stops the start with the file named: generating a key in its place
/// brought the node up as a different node over the same data, with nothing but a warning to
/// say so. A file from an earlier build, which kept a random UUID and no key, is the one file
/// given a new key — its UUID was never derived from anything to keep. A save that fails stops
/// the start too, since the next boot would otherwise generate yet another key.
pub fn load_node_identity(storage_path: &Path) -> Result<(Keypair, NodeIdentity)> {
    let identity_path = storage_path.join("node_identity.json");
    let unusable = |reason: String| {
        anyhow::anyhow!(
            "the node identity at {} cannot be used: {reason}. It holds this node's private key, \
             and the node's id is derived from it: restore it from a backup, or remove it to \
             bring the node up as a new node",
            identity_path.display()
        )
    };

    let stored = match NodeIdentity::load(identity_path.clone()) {
        Ok(stored) => Some(stored),
        Err(cluster::IdentityError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(unusable(e.to_string())),
    };
    let keypair = match stored.as_ref().and_then(|stored| stored.keypair.as_deref()) {
        Some(bytes) => Keypair::from_protobuf_encoding(bytes)
            .map_err(|e| unusable(format!("its key does not decode ({e})")))?,
        None if stored.is_some() => {
            info!("Node identity from an earlier build holds no key; generating one");
            Keypair::generate_ed25519()
        }
        None => {
            info!("No node identity yet; generating one");
            Keypair::generate_ed25519()
        }
    };

    let peer_id = PeerId::from(keypair.public());
    let mut identity = NodeIdentity::from_peer_id_bytes(&peer_id.to_bytes());
    identity.keypair = Some(
        keypair
            .to_protobuf_encoding()
            .map_err(|e| anyhow::anyhow!("the node's key cannot be encoded to be saved: {e}"))?,
    );

    // Saved only when it differs from what is on disk. Everything above is derived from the
    // key, so a boot that loaded a good file rebuilds it byte for byte, and replacing the only
    // copy of the node's private key to write back what is already there is risk bought for
    // nothing. The mode counts as a difference: a file from an earlier build carries the
    // umask's `0644`, and one rewrite settles it.
    if !(identity.matches_stored(&identity_path) && identity_file_is_owner_only(&identity_path)) {
        identity.save(&identity_path).map_err(|e| {
            anyhow::anyhow!(
                "the node identity could not be saved to {}: {e}",
                identity_path.display()
            )
        })?;
        info!("Node identity saved to {:?}", identity_path);
    }
    info!("Node UUID (deterministic): {}", identity.uuid);

    Ok((keypair, identity))
}

/// Convert seed nodes to prioritized multiaddr list.
/// Priority order: dns4 -> ip4 -> dns6 -> ip6
/// For hostnames: try dns4 first, then fallback to dns6
/// For IP addresses: use ip4/ip6 directly
fn convert_seed_nodes_to_multiaddrs(seed_nodes: &[String]) -> Vec<Multiaddr> {
    use std::net::IpAddr;

    let mut multiaddrs = Vec::new();

    for node in seed_nodes {
        // Handle IP:port or Host:port format (e.g., "192.168.1.100:9580" or "cameodb-node2:9580" or "[::1]:9580")
        // Use rsplit_once to correctly handle IPv6 addresses that contain colons
        if let Some((host, port)) = node.rsplit_once(':') {
            if let Ok(port_num) = port.parse::<u16>() {
                // Strip brackets if present (common for IPv6 literals)
                let clean_host = if host.starts_with('[') && host.ends_with(']') {
                    &host[1..host.len() - 1]
                } else {
                    host
                };

                match clean_host.parse::<IpAddr>() {
                    // For IP addresses, use ip4/ip6 directly (priority 2 and 4)
                    Ok(IpAddr::V4(_)) => {
                        let addr = format!("/ip4/{}/tcp/{}", clean_host, port_num);
                        if let Ok(ma) = addr.parse::<Multiaddr>() {
                            info!("Converted bootstrap node {} to {}", node, ma);
                            multiaddrs.push(ma);
                        }
                    }
                    Ok(IpAddr::V6(_)) => {
                        let addr = format!("/ip6/{}/tcp/{}", clean_host, port_num);
                        if let Ok(ma) = addr.parse::<Multiaddr>() {
                            info!("Converted bootstrap node {} to {}", node, ma);
                            multiaddrs.push(ma);
                        }
                    }
                    // For hostnames, prioritize dns4 first (priority 1), then fallback to dns6 (priority 3)
                    Err(_) => {
                        // Try dns4 first (priority 1)
                        let addr4 = format!("/dns4/{}/tcp/{}", clean_host, port_num);
                        if let Ok(ma) = addr4.parse::<Multiaddr>() {
                            info!("Bootstrap node {} as dns4: {}", node, ma);
                            multiaddrs.push(ma);
                        } else {
                            // Fallback to dns6 (priority 3)
                            let addr6 = format!("/dns6/{}/tcp/{}", clean_host, port_num);
                            if let Ok(ma) = addr6.parse::<Multiaddr>() {
                                info!("Bootstrap node {} as dns6: {}", node, ma);
                                multiaddrs.push(ma);
                            } else {
                                warn!("Failed to create multiaddr for bootstrap node '{}'", node);
                            }
                        }
                    }
                }
            } else {
                warn!("Invalid port in bootstrap node '{}': {}", node, port);
            }
        } else {
            // Try to parse as full multiaddr (backward compatibility)
            match node.parse::<Multiaddr>() {
                Ok(addr) => {
                    info!("Using full multiaddr bootstrap node: {}", addr);
                    multiaddrs.push(addr);
                }
                Err(e) => {
                    warn!("Invalid bootstrap node format '{}': {}", node, e);
                }
            }
        }
    }

    multiaddrs
}

fn launch_swarm_runtime(
    mut swarm: libp2p::Swarm<DhtBehaviour>,
    event_tx: UnboundedSender<CoordinatorEvent>,
    mut cmd_rx: UnboundedReceiver<SwarmCommand>,
    cmd_tx: UnboundedSender<SwarmCommand>,
    seeds: Vec<Multiaddr>,
) -> SwarmRuntimeHandle {
    let (shutdown_signal_tx, mut shutdown_signal_rx) = watch::channel(SwarmControl::Run);

    let runtime_handle = tokio::spawn(async move {
        info!("Swarm runtime task started");
        let mut metrics = SwarmRuntimeMetrics::default();
        let mut peer_book = PeerBook::default();
        let mut redial = SeedRedial::new(seeds);
        let mut missing = MissingPeers::default();

        loop {
            select! {
                _ = shutdown_signal_rx.changed() => {
                    if matches!(*shutdown_signal_rx.borrow(), SwarmControl::Shutdown) {
                        info!("Swarm shutdown signal received");
                        break;
                    }
                }
                Some(SwarmCommand::RedialSeeds) = cmd_rx.recv() => redial.check_now(),
                event = swarm.select_next_some() => {
                    metrics.total_events += 1;
                    missing.observe(&event, &mut swarm);
                    redial.observe(&event, &swarm);
                    handle_swarm_event(event, &mut metrics, &event_tx, &mut swarm, &mut peer_book);
                }
                _ = tokio::time::sleep_until(missing.next_due()), if missing.has_peers() => {
                    missing.step_due(&mut swarm);
                }
                () = until(redial.due) => redial.check(&mut swarm, &mut metrics),
            }
        }

        metrics.log_summary();
        info!("Swarm runtime task completed");
    });

    SwarmRuntimeHandle::new(shutdown_signal_tx, cmd_tx, runtime_handle)
}

/// Wait for a deadline; for one that is not set, for good.
async fn until(due: Option<tokio::time::Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

/// Commands that can be sent to the swarm runtime
#[derive(Debug)]
pub enum SwarmCommand {
    /// Check now whether the node is cut off, and redial the seeds if it is.
    RedialSeeds,
}

/// A connection to a member stays open however quiet it is: it ends when the member goes, or stops
/// answering pings. Nodes in sync have nothing to say to each other, and pings do not count as
/// activity. A limit of five minutes was met only because libp2p's identify exchange repeats as
/// often; a member whose connection is closed is taken for lost, and its writes are refused, until
/// it is dialed again.
const IDLE_CONNECTION_TIMEOUT: Duration = Duration::MAX;
/// How long a start waits for the cluster listener's address before it dials the seeds without it.
const LISTEN_ADDRESS_WAIT: Duration = Duration::from_secs(5);
/// First wait before redialing the seeds of a node with no peers, doubled per attempt.
const SEED_REDIAL_FIRST: Duration = Duration::from_secs(1);
/// Longest wait between redials of a node that stays cut off.
const SEED_REDIAL_MAX: Duration = Duration::from_secs(30);
/// First wait before the answers of a lookup are read, doubled until it ends.
const ANSWER_FIRST: Duration = Duration::from_millis(50);

/// Redials the seeds while the node has no peer at all.
///
/// Seeds were dialed once, at startup. A node that came up before the seeds were listening —
/// three nodes started together — had every dial refused and stayed alone for good: nothing
/// else dials a node that is not itself a seed. Only a node with *no* connection redials: one
/// connected peer is enough for Kademlia to find the rest, and dialing a seed by address alone
/// while connected to it would open a duplicate connection.
///
/// Nothing is due while a peer is connected: the start and the loss of the last peer set the first
/// check, and a connection ends them, with the wait they had grown to. Kept over it, a node that had
/// been alone for a while and lost its peers again soon after waited 30 s before it tried (AA25).
struct SeedRedial {
    seeds: Vec<Multiaddr>,
    backoff: Duration,
    /// When to look whether the node has a peer, and redial if not.
    due: Option<tokio::time::Instant>,
}

impl SeedRedial {
    fn new(seeds: Vec<Multiaddr>) -> Self {
        let mut redial = Self {
            seeds,
            backoff: SEED_REDIAL_FIRST,
            due: None,
        };
        redial.check_in(SEED_REDIAL_FIRST);
        redial
    }

    /// Look in `wait` from now. A node without seeds has nobody to dial.
    fn check_in(&mut self, wait: Duration) {
        if !self.seeds.is_empty() {
            self.due = Some(tokio::time::Instant::now() + wait);
        }
    }

    fn check_now(&mut self) {
        self.check_in(Duration::ZERO);
    }

    /// Take note of a connection made, and of the last one to the last peer closed.
    fn observe(
        &mut self,
        event: &SwarmEvent<DhtBehaviourEvent>,
        swarm: &libp2p::Swarm<DhtBehaviour>,
    ) {
        match event {
            SwarmEvent::ConnectionEstablished { .. } => {
                self.backoff = SEED_REDIAL_FIRST;
                self.due = None;
            }
            SwarmEvent::ConnectionClosed {
                num_established: 0, ..
            } if swarm.connected_peers().next().is_none() => self.check_in(SEED_REDIAL_FIRST),
            _ => {}
        }
    }

    fn check(
        &mut self,
        swarm: &mut libp2p::Swarm<DhtBehaviour>,
        metrics: &mut SwarmRuntimeMetrics,
    ) {
        if swarm.connected_peers().next().is_some() {
            self.due = None;
            return;
        }
        info!(
            seeds = self.seeds.len(),
            next_in_secs = self.backoff.as_secs(),
            "No connected peers; redialing seed nodes"
        );
        for addr in &self.seeds {
            if let Err(e) = swarm.dial(addr.clone()) {
                debug!("Seed redial to {} not started: {}", addr, e);
            }
        }
        // Kademlia bootstraps on the first peer connection; let the next one do it again, since
        // whatever the routing table held when this node lost its last peer is stale.
        metrics.bootstrapped = false;
        self.check_in(self.backoff);
        self.backoff = (self.backoff * 2).min(SEED_REDIAL_MAX);
    }
}

/// Finds the peers this node is not connected to and should be, until a connection to each is there:
/// those it has lost, and those it heard of from another peer and could not reach.
///
/// The seed redial covers a node with no peers at all. For a node that has one and lacks another —
/// frozen, moved, or cut off from this node alone — nothing else tries again: seeds are not redialed
/// while any peer is connected, and Kademlia dials a peer once in a lookup and leaves it at that.
///
/// A try asks the connected peers where the missing one is, since it may be at an address this node
/// has never seen, and dials what they answer. A lookup that ends without a connection is followed
/// by a dial where the peer last was, as is a try with nobody to ask. Tries wait longer and longer,
/// and begin anew at once when any peer introduces itself: it may be the one that knows (AA25).
#[derive(Default)]
struct MissingPeers {
    peers: HashMap<PeerId, MissingPeer>,
}

struct MissingPeer {
    /// Where it last was, once it has been taken out of the routing table.
    last_at: Vec<Multiaddr>,
    /// The wait after this try.
    backoff: Duration,
    /// When to try again; while a lookup is under way, when to read its answers.
    due: tokio::time::Instant,
    lookup: Option<Lookup>,
}

/// A lookup under way.
struct Lookup {
    id: kad::QueryId,
    /// The wait until its answers are read again.
    wait: Duration,
    /// Answered addresses that were dialed.
    dialed: Vec<Multiaddr>,
}

impl MissingPeer {
    fn new() -> Self {
        Self {
            last_at: Vec::new(),
            backoff: SEED_REDIAL_FIRST,
            due: tokio::time::Instant::now() + SEED_REDIAL_FIRST,
            lookup: None,
        }
    }

    /// The next step for `peer`, which is due.
    fn step(&mut self, peer: PeerId, swarm: &mut libp2p::Swarm<DhtBehaviour>) {
        if self.lookup.is_some() {
            self.dial_answers(peer, swarm);
        } else if swarm.connected_peers().next().is_some() {
            self.look_up(peer, swarm);
        } else {
            self.dial_last(peer, swarm);
        }
    }

    /// Ask the connected peers where `peer` is.
    ///
    /// It is taken out of the routing table first. A lookup begins with the peers in the table, so
    /// it tried this one at its old address before anyone had answered, and then had no use for
    /// the new address it was told: two nodes stayed apart until libp2p's own refresh, five
    /// minutes later.
    fn look_up(&mut self, peer: PeerId, swarm: &mut libp2p::Swarm<DhtBehaviour>) {
        let kademlia = &mut swarm.behaviour_mut().kademlia;
        if let Some(entry) = kademlia.remove_peer(&peer) {
            self.last_at = entry.node.value.into_vec();
        }
        debug!(%peer, "Asking the connected peers where a missing one is");
        self.lookup = Some(Lookup {
            id: kademlia.get_closest_peers(peer),
            wait: ANSWER_FIRST,
            dialed: Vec::new(),
        });
        self.due = tokio::time::Instant::now() + ANSWER_FIRST;
    }

    /// Dial the addresses answered so far that are news.
    ///
    /// Kademlia dials an answer itself, but not while another dial of the peer is under way, and
    /// one to a machine that is gone hangs for ten seconds. This one goes beside it.
    fn dial_answers(&mut self, peer: PeerId, swarm: &mut libp2p::Swarm<DhtBehaviour>) {
        let Some(lookup) = &mut self.lookup else {
            return;
        };
        // What a lookup has been told, it hands to whoever dials the peer, and no event says it.
        let answers = swarm
            .behaviour_mut()
            .kademlia
            .handle_pending_outbound_connection(
                ConnectionId::new_unchecked(0),
                Some(peer),
                &[],
                Endpoint::Dialer,
            );
        let mut news = answers.unwrap_or_default();
        news.retain(|at| !self.last_at.contains(at) && !lookup.dialed.contains(at));
        lookup.wait = (lookup.wait * 2).min(SEED_REDIAL_MAX);
        self.due = tokio::time::Instant::now() + lookup.wait;
        if news.is_empty() {
            return;
        }
        debug!(%peer, addresses = ?news, "Dialing a missing peer where another says it is");
        lookup.dialed.extend(news.iter().cloned());
        let opts = DialOpts::peer_id(peer)
            .condition(PeerCondition::Disconnected)
            .addresses(news)
            .build();
        if let Err(e) = swarm.dial(opts) {
            debug!(%peer, error = %e, "Dial of a missing peer not started");
        }
    }

    /// Dial `peer` where it last was, and wait for the next try. Only when no dial of it is under
    /// way, so one left hanging on a frozen peer is not stacked on: it completes when the peer
    /// resumes.
    fn dial_last(&mut self, peer: PeerId, swarm: &mut libp2p::Swarm<DhtBehaviour>) {
        self.lookup = None;
        self.due = tokio::time::Instant::now() + self.backoff;
        self.backoff = (self.backoff * 2).min(SEED_REDIAL_MAX);
        let opts = DialOpts::peer_id(peer)
            .condition(PeerCondition::DisconnectedAndNotDialing)
            .addresses(self.last_at.clone())
            .extend_addresses_through_behaviour()
            .build();
        match swarm.dial(opts) {
            Ok(()) => debug!(%peer, "Dialing a missing peer where it last was"),
            Err(e) => debug!(%peer, error = %e, "Dial of a missing peer not started"),
        }
    }
}

impl MissingPeers {
    fn has_peers(&self) -> bool {
        !self.peers.is_empty()
    }

    fn next_due(&self) -> tokio::time::Instant {
        self.peers
            .values()
            .map(|missing| missing.due)
            .min()
            .unwrap_or_else(|| tokio::time::Instant::now() + SEED_REDIAL_MAX)
    }

    /// Take note of what makes a peer missing, what brings it back, and what is a reason to try
    /// again now.
    fn observe(
        &mut self,
        event: &SwarmEvent<DhtBehaviourEvent>,
        swarm: &mut libp2p::Swarm<DhtBehaviour>,
    ) {
        match event {
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established: 0,
                ..
            } => {
                self.peers.insert(*peer_id, MissingPeer::new());
            }
            SwarmEvent::OutgoingConnectionError {
                peer_id: Some(peer),
                ..
            } if !swarm.is_connected(peer) => {
                self.peers.entry(*peer).or_insert_with(MissingPeer::new);
            }
            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                self.peers.remove(peer_id);
            }
            // Due rather than asked here: the peer is in the routing table, and so among those
            // asked, once this event has been handled.
            SwarmEvent::Behaviour(DhtBehaviourEvent::Identify(identify::Event::Received {
                ..
            })) => {
                for missing in self.peers.values_mut() {
                    missing.lookup = None;
                    missing.backoff = SEED_REDIAL_FIRST;
                    missing.due = tokio::time::Instant::now();
                }
            }
            SwarmEvent::Behaviour(DhtBehaviourEvent::Kademlia(
                kad::Event::OutboundQueryProgressed { id, .. },
            )) => {
                let ended = |missing: &MissingPeer| {
                    let lookup = missing.lookup.as_ref();
                    lookup.is_some_and(|lookup| lookup.id == *id)
                };
                let mut peers = self.peers.iter_mut();
                if let Some((peer, missing)) = peers.find(|(_, missing)| ended(missing)) {
                    missing.dial_last(*peer, swarm);
                }
            }
            _ => {}
        }
    }

    /// The next step for each peer that is due.
    fn step_due(&mut self, swarm: &mut libp2p::Swarm<DhtBehaviour>) {
        let now = tokio::time::Instant::now();
        for (peer, missing) in self.peers.iter_mut().filter(|(_, m)| m.due <= now) {
            missing.step(*peer, swarm);
        }
    }
}

fn handle_swarm_event(
    event: SwarmEvent<DhtBehaviourEvent>,
    metrics: &mut SwarmRuntimeMetrics,
    event_tx: &UnboundedSender<CoordinatorEvent>,
    swarm: &mut libp2p::Swarm<DhtBehaviour>,
    peer_book: &mut PeerBook,
) {
    match event {
        SwarmEvent::Behaviour(behaviour_event) => {
            metrics.behaviour_events += 1;
            handle_behaviour_event(behaviour_event, metrics, event_tx, swarm, peer_book);
        }
        SwarmEvent::NewListenAddr { address, .. } => {
            info!("Swarm listening on: {}", address);
        }
        SwarmEvent::ExpiredListenAddr { address, .. } => {
            warn!("Listen address expired: {}", address);
        }
        SwarmEvent::ConnectionEstablished {
            peer_id,
            established_in,
            endpoint,
            num_established,
            ..
        } => {
            metrics.connections_established += 1;
            info!(
                "Connection established with {} ({} ms, {} open)",
                peer_id,
                established_in.as_millis(),
                num_established
            );
            // Two nodes dialing each other at once always open a second connection; the address
            // of the first stands for the peer.
            peer_book.entry(peer_id).or_insert_with(|| MetPeer {
                address: endpoint.get_remote_address().to_string(),
                announced: false,
            });

            // Trigger bootstrap on first non-self peer connection
            if !metrics.bootstrapped && peer_id != *swarm.local_peer_id() {
                let kad_has_peer = {
                    let kad = &mut swarm.behaviour_mut().kademlia;
                    kad.kbuckets().any(|b| !b.is_empty())
                };

                if kad_has_peer {
                    match swarm.behaviour_mut().bootstrap_kademlia() {
                        Ok(_) => {
                            metrics.bootstrapped = true;
                            info!(
                                "Kademlia DHT bootstrap triggered on first peer connect ({})",
                                peer_id
                            );
                        }
                        Err(e) => {
                            warn!(
                                "Deferred bootstrap failed on peer connect {}: {}",
                                peer_id, e
                            );
                        }
                    }
                } else {
                    info!("Deferring bootstrap: Kademlia has no known peers yet");
                }
            }
        }
        SwarmEvent::ConnectionClosed {
            peer_id,
            cause,
            num_established,
            ..
        } => {
            metrics.connections_closed += 1;
            info!(
                "Connection closed with {} ({:?}, {} still open)",
                peer_id, cause, num_established
            );
            // The peer is lost when its last connection goes, not its first. Closing one of
            // several — an idle duplicate reaching the idle timeout — used to mark a live peer
            // lost, with nothing to bring it back until some new connection opened.
            if num_established > 0 {
                return;
            }
            peer_book.remove(&peer_id);
            let _ = event_tx.send(CoordinatorEvent::PeerLost {
                node_id: node_of(&peer_id),
            });
        }
        SwarmEvent::Dialing {
            peer_id,
            connection_id,
        } => match peer_id {
            Some(peer) => debug!("Dialing peer: {} (conn {:?})", peer, connection_id),
            None => debug!("Dialing new peer address (conn {:?})", connection_id),
        },
        SwarmEvent::IncomingConnection {
            local_addr,
            send_back_addr,
            connection_id,
        } => {
            info!(
                "Incoming connection on {} from {} (conn {:?})",
                local_addr, send_back_addr, connection_id
            );
        }
        SwarmEvent::IncomingConnectionError {
            local_addr,
            send_back_addr,
            connection_id,
            error,
            peer_id,
        } => {
            warn!(
                "Incoming connection error on {} from {:?} (conn {:?}, peer {:?}): {}",
                local_addr, send_back_addr, connection_id, peer_id, error
            );
        }
        SwarmEvent::OutgoingConnectionError {
            peer_id,
            connection_id,
            error,
        } => {
            warn!(
                "Outgoing connection error to {:?} (conn {:?}): {}",
                peer_id, connection_id, error
            );
            let _ = event_tx.send(CoordinatorEvent::DialFailed {
                peer_id: peer_id.map(|p| p.to_string()),
                error: error.to_string(),
            });
        }
        SwarmEvent::ListenerClosed {
            listener_id,
            addresses,
            reason,
            ..
        } => {
            warn!(
                "Listener {:?} closed: {:?} (addresses: {:?})",
                listener_id, reason, addresses
            );
        }
        SwarmEvent::ListenerError { listener_id, error } => {
            warn!("Listener {:?} error: {}", listener_id, error);
        }
        other => {
            debug!("Swarm event: {:?}", other);
        }
    }
}

fn handle_behaviour_event(
    event: DhtBehaviourEvent,
    metrics: &mut SwarmRuntimeMetrics,
    event_tx: &UnboundedSender<CoordinatorEvent>,
    swarm: &mut libp2p::Swarm<DhtBehaviour>,
    peer_book: &mut PeerBook,
) {
    match event {
        DhtBehaviourEvent::Kademlia(kad_event) => {
            handle_kademlia_event(kad_event, metrics, event_tx, swarm)
        }
        DhtBehaviourEvent::Kameo(kameo_event) => {
            handle_kameo_event(kameo_event, swarm);
        }
        DhtBehaviourEvent::Identify(identify_event) => {
            handle_identify_event(identify_event, event_tx, swarm, peer_book);
        }
        DhtBehaviourEvent::Ping(ping_event) => {
            handle_ping_event(ping_event, event_tx, swarm);
        }
    }
}

/// The ping settings for this node, or `None` when pinging is turned off.
fn ping_config(config: &ClusterConfig) -> Option<libp2p::ping::Config> {
    if config.ping_interval_secs == 0 {
        info!("Peer liveness pings disabled (ping_interval_secs = 0)");
        return None;
    }
    let interval = Duration::from_secs(config.ping_interval_secs);
    let timeout = Duration::from_secs(config.ping_timeout_secs.max(1));
    info!(
        interval_secs = interval.as_secs(),
        timeout_secs = timeout.as_secs(),
        "Peer liveness pings enabled"
    );
    Some(
        libp2p::ping::Config::new()
            .with_interval(interval)
            .with_timeout(timeout),
    )
}

/// Close a connection whose peer stopped answering pings.
///
/// A peer that hangs, is paused, or is cut off without its TCP connection closing stays
/// "connected" as far as the transport knows, and every request to it waits out its full
/// timeout. libp2p reports the failed ping but no longer closes anything itself; closing here
/// fails the requests in flight on that connection at once, and — when it was the peer's last
/// connection — raises `PeerLost`, which marks the peer disconnected (its shards stay assigned).
///
/// `Unsupported` is a peer without the protocol — an older node in a rolling upgrade — not a
/// dead one, and is left alone.
fn handle_ping_event(
    event: libp2p::ping::Event,
    event_tx: &UnboundedSender<CoordinatorEvent>,
    swarm: &mut libp2p::Swarm<DhtBehaviour>,
) {
    use libp2p::ping::Failure;
    match event.result {
        Ok(rtt) => debug!(peer = %event.peer, rtt_ms = rtt.as_millis(), "ping"),
        Err(Failure::Unsupported) => {
            debug!(peer = %event.peer, "peer does not support ping; not monitoring it")
        }
        Err(failure) => {
            warn!(
                peer = %event.peer,
                connection = ?event.connection,
                error = %failure,
                "Peer failed a liveness ping; closing the connection"
            );
            swarm.close_connection(event.connection);
            let _ = event_tx.send(CoordinatorEvent::PeerUnresponsive {
                peer_id: event.peer.to_string(),
                error: failure.to_string(),
            });
        }
    }
}

fn handle_kademlia_event(
    event: kad::Event,
    metrics: &mut SwarmRuntimeMetrics,
    event_tx: &UnboundedSender<CoordinatorEvent>,
    swarm: &mut libp2p::Swarm<DhtBehaviour>,
) {
    match event {
        kad::Event::RoutingUpdated {
            peer, addresses, ..
        } => {
            metrics.kademlia_updates += 1;
            let addr_vec: Vec<_> = addresses.iter().cloned().collect();
            let addr_count = addr_vec.len();
            info!(
                "Routing table updated for {} ({} addresses)",
                peer, addr_count
            );

            // Add addresses to Kademlia routing table
            for addr in &addr_vec {
                swarm
                    .behaviour_mut()
                    .kademlia
                    .add_address(&peer, addr.clone());
            }

            // Dial the peer to establish connection for Kameo actor communication. Not one that is
            // connected: kameo takes a dial of a peer that comes to nothing, one refused as not
            // needed included, for the end of every request the peer is answering.
            if peer != *swarm.local_peer_id()
                && !swarm.is_connected(&peer)
                && let Some(addr) = select_preferred_address(&addr_vec)
            {
                // Only when not already dialing: every routing update used to open another
                // connection — four or five per peer on first contact, each one re-running
                // identify and discovery.
                let opts = DialOpts::peer_id(peer)
                    .condition(PeerCondition::DisconnectedAndNotDialing)
                    .addresses(vec![addr.clone()])
                    .build();
                match swarm.dial(opts) {
                    Ok(_) => info!("Dialing Kademlia-discovered peer: {} at {}", peer, addr),
                    Err(e) => {
                        debug!("Failed to dial peer {}: {}", peer, e);
                    }
                }
            }

            let _ = event_tx.send(CoordinatorEvent::RoutingUpdated {
                peer_id: peer.to_string(),
                address_count: addr_count,
            });
        }
        kad::Event::OutboundQueryProgressed {
            id, result, stats, ..
        } => {
            debug!(
                "Kademlia query {:?} progressed: result={:?}, stats={:?}",
                id, result, stats
            );
        }
        kad::Event::InboundRequest { request } => {
            debug!("Kademlia inbound request: {:?}", request);
        }
        other => {
            debug!("Kademlia event: {:?}", other);
        }
    }
}

fn handle_kameo_event(event: kameo::remote::Event, _swarm: &mut libp2p::Swarm<DhtBehaviour>) {
    use kameo::remote::Event;

    match event {
        Event::Registry(registry_event) => {
            debug!("Kameo registry event: {:?}", registry_event);
        }
        Event::Messaging(msg_event) => {
            debug!("Kameo messaging event: {:?}", msg_event);
        }
    }
}

fn handle_identify_event(
    event: identify::Event,
    event_tx: &UnboundedSender<CoordinatorEvent>,
    swarm: &mut libp2p::Swarm<DhtBehaviour>,
    peer_book: &mut PeerBook,
) {
    // A peer is announced once it has introduced itself, and on this connection it would try again
    // only minutes later. A new one begins with it, and the peer is looked for as soon as it has no
    // other ([`MissingPeers`]).
    if let identify::Event::Error {
        peer_id,
        connection_id,
        error,
    } = &event
        && peer_book
            .get_mut(peer_id)
            .is_some_and(|peer| !peer.announced)
    {
        warn!(peer = %peer_id, %error, "Peer did not introduce itself; closing the connection to begin anew");
        swarm.close_connection(*connection_id);
        return;
    }
    if let identify::Event::Received {
        peer_id,
        info,
        connection_id: _,
    } = event
    {
        info!(
            "Identify: Received info from peer {} ({} addrs, agent: {})",
            peer_id,
            info.listen_addrs.len(),
            info.agent_version
        );

        // Add discovered addresses to Kademlia routing table
        for addr in &info.listen_addrs {
            info!("   - Address: {}", addr);
            swarm
                .behaviour_mut()
                .kademlia
                .add_address(&peer_id, addr.clone());
        }

        let Some(peer) = peer_book.get_mut(&peer_id) else {
            return;
        };
        if peer.announced {
            return;
        }
        // Without an address the peer is known and its actors are not found yet: it is announced
        // again when it has one.
        peer.announced = !info.listen_addrs.is_empty();
        let _ = event_tx.send(CoordinatorEvent::PeerDiscovered {
            node_id: node_of(&peer_id),
            address: peer.address.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A seed is this node only at this node's port: two nodes on one host share the IP.
    #[test]
    fn a_seed_is_this_node_only_at_its_own_port() {
        let own: Multiaddr = "/ip4/127.0.0.1/tcp/9701".parse().unwrap();
        let seed = |addr: &str| is_own_address(&addr.parse().unwrap(), &own);
        assert!(seed("/ip4/127.0.0.1/tcp/9701"));
        assert!(
            !seed("/ip4/127.0.0.1/tcp/9702"),
            "another node on this host"
        );
        assert!(seed("/dns4/localhost/tcp/9701"));
        assert!(!seed("/dns4/localhost/tcp/9702"));
        assert!(
            !seed("/ip4/10.0.0.2/tcp/9701"),
            "another host at the same port"
        );
    }

    /// A first boot generates and saves the key; every later boot reads the same one back, and
    /// so comes up as the same node.
    #[test]
    fn a_node_identity_is_generated_once_and_then_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (first_key, first) = load_node_identity(dir.path()).expect("first boot");
        let (again_key, again) = load_node_identity(dir.path()).expect("second boot");
        assert_eq!(first.uuid, again.uuid);
        assert_eq!(first_key.public(), again_key.public());
    }

    /// No dial leaves from the listening port, whoever makes it. Two nodes that dial each other
    /// from there at the same moment make one connection of it, on which both are the caller: the
    /// handshake fails on both, and clusters of four did not form for it (AA25).
    #[tokio::test]
    async fn no_dial_leaves_from_the_listening_port() {
        for psk in [None, Some(PreSharedKey::new([7; 32]))] {
            let (mut here, mut there) = (dht_swarm_with(psk), dht_swarm_with(psk));
            let mut listening = Vec::new();
            for swarm in [&mut here, &mut there] {
                listen(swarm, "/ip4/127.0.0.1/tcp/0".parse().unwrap())
                    .await
                    .expect("listen");
                listening.push(swarm.listeners().next().expect("an address").clone());
            }
            there.dial(listening[0].clone()).expect("dial");
            let dialed_from = async {
                loop {
                    select! {
                        event = here.select_next_some() => {
                            if let SwarmEvent::IncomingConnection { send_back_addr, .. } = event {
                                break send_back_addr;
                            }
                        }
                        _ = there.select_next_some() => {}
                    }
                }
            };
            let from = tokio::time::timeout(Duration::from_secs(10), dialed_from)
                .await
                .expect("dialed");
            assert_ne!(from, listening[1], "from the port it listens on");
        }
    }

    fn dht_swarm() -> libp2p::Swarm<DhtBehaviour> {
        dht_swarm_with(None)
    }

    fn dht_swarm_with(psk: Option<PreSharedKey>) -> libp2p::Swarm<DhtBehaviour> {
        dht_swarm_of(Keypair::generate_ed25519(), psk)
    }

    fn dht_swarm_of(keypair: Keypair, psk: Option<PreSharedKey>) -> libp2p::Swarm<DhtBehaviour> {
        let behaviour = DhtBehaviour::new(
            PeerId::from(keypair.public()),
            Some(libp2p::kad::Mode::Server),
            keypair.public(),
            1024 * 1024,
            5,
        )
        .expect("behaviour");
        build_swarm(keypair, behaviour, psk).expect("swarm")
    }

    /// A node dials its seeds once its own listener has an address: identify tells a peer the
    /// addresses the node has at that moment, and a peer told none cannot look the node up.
    #[tokio::test]
    async fn a_node_has_an_address_before_it_dials() {
        let mut swarm = dht_swarm();
        listen(&mut swarm, "/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .expect("listen");
        assert_eq!(swarm.listeners().count(), 1);
    }

    /// An address that comes after the first exchange with a peer reaches the peer when it comes,
    /// not with the next periodic exchange five minutes later.
    #[tokio::test]
    async fn a_later_address_is_told_to_the_peers_already_met() {
        let (mut seed, mut late) = (dht_swarm(), dht_swarm());
        listen(&mut seed, "/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .expect("listen");
        let at = seed.listeners().next().expect("an address").clone();
        late.dial(at).expect("dial");
        let late_id = *late.local_peer_id();
        let (event_tx, _events) = unbounded_channel();
        let mut metrics = SwarmRuntimeMetrics::default();
        let mut peer_book = PeerBook::default();
        let mut listening = false;

        let routable = async {
            loop {
                select! {
                    event = seed.select_next_some() => {
                        if let SwarmEvent::Behaviour(DhtBehaviourEvent::Identify(
                            identify::Event::Received { info, .. },
                        )) = &event
                            && !listening
                        {
                            assert!(info.listen_addrs.is_empty(), "met without an address");
                            late.listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                                .expect("listen");
                            listening = true;
                        }
                        handle_swarm_event(event, &mut metrics, &event_tx, &mut seed, &mut peer_book);
                    }
                    _ = late.select_next_some() => {}
                }
                let kademlia = &mut seed.behaviour_mut().kademlia;
                if kademlia
                    .kbuckets()
                    .any(|b| b.iter().any(|e| e.node.key.preimage() == &late_id))
                {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), routable)
            .await
            .expect("the seed can route to the late node");
    }

    /// The seed check is due from the start until it finds a peer, and again once the last one is
    /// lost; never while one is connected, nor on a node without seeds.
    #[tokio::test]
    async fn the_seeds_are_looked_at_only_without_a_peer() {
        let (mut here, mut there) = (dht_swarm(), dht_swarm());
        listen(&mut there, "/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .expect("listen");
        let seed = there.listeners().next().expect("an address").clone();
        let mut metrics = SwarmRuntimeMetrics::default();
        assert_eq!(SeedRedial::new(Vec::new()).due, None, "nobody to dial");

        let mut redial = SeedRedial::new(vec![seed]);
        assert!(redial.due.is_some(), "the start sets the first");
        redial.check(&mut here, &mut metrics);
        assert!(redial.due.is_some(), "alone, it is tried again");
        assert!(redial.backoff > SEED_REDIAL_FIRST, "and waits longer");

        let there_peer = *there.local_peer_id();
        let met_and_lost = async {
            loop {
                select! {
                    event = here.select_next_some() => {
                        redial.observe(&event, &here);
                        match event {
                            SwarmEvent::ConnectionEstablished { .. } => {
                                assert_eq!(redial.due, None, "a peer is connected");
                                here.disconnect_peer_id(there_peer).expect("connected");
                            }
                            SwarmEvent::ConnectionClosed { num_established: 0, .. } => break,
                            _ => {}
                        }
                    }
                    _ = there.select_next_some() => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), met_and_lost)
            .await
            .expect("met and lost");
        let due = redial.due.expect("the last peer is gone");
        assert!(due <= tokio::time::Instant::now() + SEED_REDIAL_FIRST);
        assert_eq!(redial.backoff, SEED_REDIAL_FIRST);
    }

    /// A node as it runs.
    struct Running {
        runtime: SwarmRuntimeHandle,
        events: UnboundedReceiver<CoordinatorEvent>,
        at: Multiaddr,
    }

    impl Running {
        async fn start(key: &Keypair, at: &str, seeds: &[&Multiaddr]) -> Self {
            let mut swarm = dht_swarm_of(key.clone(), None);
            listen(&mut swarm, at.parse().unwrap())
                .await
                .expect("listen");
            let at = swarm.listeners().next().expect("an address").clone();
            let seeds: Vec<Multiaddr> = seeds.iter().copied().cloned().collect();
            for seed in &seeds {
                swarm.dial(seed.clone()).expect("dial");
            }
            let (event_tx, events) = unbounded_channel();
            let (cmd_tx, cmd_rx) = unbounded_channel();
            let runtime = launch_swarm_runtime(swarm, event_tx, cmd_rx, cmd_tx, seeds);
            Self {
                runtime,
                events,
                at,
            }
        }

        async fn stop(self) {
            self.runtime.shutdown().expect("running");
            let wait = Duration::from_secs(5);
            self.runtime.wait_for_shutdown(wait).await.expect("stopped");
        }

        async fn meets(&mut self, peer: &Keypair) {
            let peer = node_of(&PeerId::from(peer.public()));
            let met = async {
                while !matches!(
                    self.events.recv().await.expect("running"),
                    CoordinatorEvent::PeerDiscovered { node_id, .. } if node_id == peer
                ) {}
            };
            let met = tokio::time::timeout(Duration::from_secs(10), met).await;
            assert!(met.is_ok(), "{peer} not met");
        }
    }

    /// A seed, a node back at a new address that has met it, and one that has the other only where
    /// it was: that one's swarm, the peer to find, and the two that run.
    async fn one_that_stayed() -> (libp2p::Swarm<DhtBehaviour>, PeerId, [Running; 2]) {
        const ANY: &str = "/ip4/127.0.0.1/tcp/0";
        let moved_key = Keypair::generate_ed25519();
        let mut seed = Running::start(&Keypair::generate_ed25519(), ANY, &[]).await;
        let moved = Running::start(&moved_key, ANY, &[&seed.at]).await;
        seed.meets(&moved_key).await;
        // Until it has asked the seed who else there is: it is not to find the third by itself.
        tokio::time::sleep(Duration::from_secs(1)).await;

        let mut stayed = dht_swarm();
        let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let left = format!("/ip4/127.0.0.1/tcp/{}", gone.local_addr().unwrap().port());
        drop(gone);
        let moved_peer = PeerId::from(moved_key.public());
        let kademlia = &mut stayed.behaviour_mut().kademlia;
        kademlia.add_address(&moved_peer, left.parse().unwrap());
        (stayed, moved_peer, [seed, moved])
    }

    /// The peer and address of an introduction.
    fn introduced(event: &SwarmEvent<DhtBehaviourEvent>) -> Option<(PeerId, Multiaddr)> {
        match event {
            SwarmEvent::Behaviour(DhtBehaviourEvent::Identify(identify::Event::Received {
                peer_id,
                info,
                ..
            })) => Some((*peer_id, info.listen_addrs[0].clone())),
            _ => None,
        }
    }

    /// One lookup is enough to reach a peer that the routing table still has at the address it left:
    /// what another peer answers is dialed.
    #[tokio::test]
    async fn a_lookup_goes_by_the_answer_and_not_by_the_routing_table() {
        let (mut stayed, moved, [seed, other]) = one_that_stayed().await;
        stayed.dial(seed.at.clone()).expect("dial");
        let found = async {
            loop {
                let event = stayed.select_next_some().await;
                if let SwarmEvent::ConnectionEstablished { peer_id, .. } = event
                    && peer_id == moved
                {
                    break;
                }
                if let Some((peer, at)) = introduced(&event)
                    && peer != moved
                {
                    stayed.behaviour_mut().kademlia.add_address(&peer, at);
                    MissingPeer::new().look_up(moved, &mut stayed);
                }
            }
        };
        let done = tokio::time::timeout(Duration::from_secs(5), found).await;
        assert!(done.is_ok(), "not dialed where the seed said it is");
        tokio::join!(seed.stop(), other.stop());
    }

    /// A dial that hangs, as one to a machine that is gone does, keeps nobody from the address
    /// another peer answered.
    #[tokio::test]
    async fn a_dial_that_hangs_is_not_waited_for() {
        let (mut stayed, moved, [seed, other]) = one_that_stayed().await;
        // Takes the connection and never says a word.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("/ip4/127.0.0.1/tcp/{}", silent.local_addr().unwrap().port());
        let hanging = DialOpts::peer_id(moved)
            .addresses(vec![at.parse().unwrap()])
            .build();
        stayed.dial(hanging).expect("dial");
        stayed.dial(seed.at.clone()).expect("dial");

        let mut missing = MissingPeers::default();
        missing.peers.insert(moved, MissingPeer::new());
        let found = async {
            while missing.has_peers() {
                select! {
                    event = stayed.select_next_some() => {
                        missing.observe(&event, &mut stayed);
                        if let Some((peer, at)) = introduced(&event) {
                            stayed.behaviour_mut().kademlia.add_address(&peer, at);
                        }
                    }
                    _ = tokio::time::sleep_until(missing.next_due()) => {
                        missing.step_due(&mut stayed);
                    }
                }
            }
        };
        let done = tokio::time::timeout(Duration::from_secs(5), found).await;
        assert!(done.is_ok(), "waited for the dial that hangs");
        tokio::join!(seed.stop(), other.stop());
    }

    /// A peer that could not be reached is missing from then on, met before or not; a peer that
    /// introduces itself is asked for it at once, and it is no longer missing once connected.
    #[tokio::test]
    async fn a_peer_that_was_not_reached_is_looked_for_until_it_is() {
        let (mut stayed, moved, [seed, other]) = one_that_stayed().await;
        let mut missing = MissingPeers::default();
        stayed.dial(moved).expect("dial where it was");
        let found = async {
            let mut asked = false;
            loop {
                let event = stayed.select_next_some().await;
                missing.observe(&event, &mut stayed);
                if let SwarmEvent::OutgoingConnectionError { .. } = event
                    && !asked
                {
                    let wait = missing.peers[&moved].due - tokio::time::Instant::now();
                    assert!(wait > SEED_REDIAL_FIRST / 2, "tried again in {wait:?}");
                    stayed.dial(seed.at.clone()).expect("dial");
                }
                if let Some((peer, at)) = introduced(&event)
                    && peer != moved
                {
                    stayed.behaviour_mut().kademlia.add_address(&peer, at);
                    missing.step_due(&mut stayed);
                    assert!(missing.peers[&moved].lookup.is_some(), "asked at once");
                    asked = true;
                }
                if !missing.has_peers() && asked {
                    break;
                }
            }
        };
        let done = tokio::time::timeout(Duration::from_secs(5), found).await;
        assert!(done.is_ok(), "still missing");
        assert!(stayed.is_connected(&moved));
        tokio::join!(seed.stop(), other.stop());
    }

    /// Who a peer is comes from its connection, under the id the peer gave itself from its key. It
    /// is announced once, whatever identify repeats, and lost by the same id.
    #[tokio::test]
    async fn a_peer_is_announced_once_by_the_id_its_key_gives() {
        let (mut here, mut there) = (dht_swarm(), dht_swarm());
        let own_id = NodeIdentity::from_peer_id_bytes(&there.local_peer_id().to_bytes()).uuid;
        for swarm in [&mut here, &mut there] {
            listen(swarm, "/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .expect("listen");
        }
        let at = here.listeners().next().expect("an address").clone();
        let (event_tx, mut events) = unbounded_channel();
        let mut metrics = SwarmRuntimeMetrics::default();
        let mut peer_book = PeerBook::default();
        // Two connections, as when two nodes dial each other at once: two introductions.
        for _ in 0..2 {
            there.dial(at.clone()).expect("dial");
        }
        let there_peer = *there.local_peer_id();
        let mut introductions = 0;
        let mut left = false;
        let met_and_lost = async {
            loop {
                select! {
                    event = here.select_next_some() => {
                        introductions += usize::from(matches!(
                            event,
                            SwarmEvent::Behaviour(DhtBehaviourEvent::Identify(
                                identify::Event::Received { .. }
                            ))
                        ));
                        let gone = matches!(
                            event,
                            SwarmEvent::ConnectionClosed { num_established: 0, .. }
                        );
                        handle_swarm_event(event, &mut metrics, &event_tx, &mut here, &mut peer_book);
                        if gone {
                            break;
                        }
                        if introductions == 2 && !left {
                            left = true;
                            here.disconnect_peer_id(there_peer).expect("connected");
                        }
                    }
                    _ = there.select_next_some() => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), met_and_lost)
            .await
            .expect("met twice, then lost");
        drop(event_tx);
        let mut heard = Vec::new();
        while let Some(event) = events.recv().await {
            match event {
                CoordinatorEvent::PeerDiscovered { node_id, .. } => heard.push(("met", node_id)),
                CoordinatorEvent::PeerLost { node_id } => heard.push(("lost", node_id)),
                _ => {}
            }
        }
        assert_eq!(heard, [("met", own_id), ("lost", own_id)]);
    }

    /// A file that is there and cannot be used stops the start, and is left as it was for an
    /// operator to restore: a new key would bring the node up as another node over this data.
    #[test]
    fn a_damaged_node_identity_stops_the_start() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("node_identity.json");
        load_node_identity(dir.path()).expect("first boot");
        let mut stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");

        for damaged in ["{ truncated".to_string(), {
            stored["keypair"] = serde_json::json!([1, 2, 3]);
            stored.to_string()
        }] {
            std::fs::write(&path, &damaged).expect("damage the file");
            let refusal = load_node_identity(dir.path())
                .expect_err("a damaged identity must stop the start")
                .to_string();
            assert!(refusal.contains("node_identity.json"), "{refusal}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                damaged,
                "the file is left for the operator"
            );
        }
    }

    /// An earlier build kept a random UUID and no key; that file is given a key, since its UUID
    /// was never derived from anything to keep.
    #[test]
    fn a_node_identity_without_a_key_is_given_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let earlier = NodeIdentity::new();
        earlier
            .save(&dir.path().join("node_identity.json"))
            .expect("save");
        let (key, identity) = load_node_identity(dir.path()).expect("boot");
        assert_ne!(identity.uuid, earlier.uuid);
        let (again, _) = load_node_identity(dir.path()).expect("next boot");
        assert_eq!(key.public(), again.public(), "and keeps it from then on");
    }

    #[test]
    fn test_convert_seed_nodes() {
        let inputs = vec![
            "127.0.0.1:9580".to_string(),
            "cameodb-node2:9580".to_string(),
            "[::1]:9580".to_string(),
            "192.168.1.50:4000".to_string(),
            "/ip4/10.0.0.1/tcp/8000".to_string(), // Direct multiaddr
        ];

        let results = convert_seed_nodes_to_multiaddrs(&inputs);

        assert_eq!(results.len(), 5);
        assert_eq!(results[0].to_string(), "/ip4/127.0.0.1/tcp/9580");
        assert_eq!(results[1].to_string(), "/dns4/cameodb-node2/tcp/9580");
        assert_eq!(results[2].to_string(), "/ip6/::1/tcp/9580");
        assert_eq!(results[3].to_string(), "/ip4/192.168.1.50/tcp/4000");
        assert_eq!(results[4].to_string(), "/ip4/10.0.0.1/tcp/8000");
    }

    #[test]
    fn test_convert_invalid_nodes() {
        let inputs = vec![
            "invalid:port".to_string(), // Invalid port
            "nodoport".to_string(),     // No port
        ];

        let results = convert_seed_nodes_to_multiaddrs(&inputs);
        assert_eq!(results.len(), 0);
    }

    /// A poisoned join-handle slot must not panic the shutdown that follows.
    ///
    /// `wait_for_shutdown` takes the runtime's join handle out of its mutex; a
    /// `.lock().unwrap()` there would turn one contained panic into a panic on every later
    /// shutdown, contradicting the `panic = "unwind"posture the release chose. The slot
    /// holds only ownership of a handle, so recovering the guard is safe and matches what the
    /// rest of the process does.
    #[tokio::test]
    async fn a_poisoned_join_handle_slot_does_not_poison_shutdown() {
        let handle = SwarmRuntimeHandle::inert();
        let slot = Arc::clone(&handle.runtime_join_handle);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = slot.lock().unwrap();
            panic!("the contained panic the slot is expected to survive");
        }));
        assert!(
            slot.is_poisoned(),
            "the fixture must leave the slot poisoned"
        );

        handle
            .wait_for_shutdown(std::time::Duration::from_millis(10))
            .await
            .expect("shutdown recovers the guard rather than panicking");
    }
}
