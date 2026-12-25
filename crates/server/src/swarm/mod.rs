//! Custom Swarm Orchestrator & Event Loop for CameoDB Distributed Database
//!
//! This module implements the main orchestration logic for the custom libp2p swarm,
//! following the ANOTHER APPROACH architecture. It provides the entry point for
//! swarm initialization and manages the event loop processing.

pub mod behaviour;
pub mod utils;

use crate::config::ClusterConfig;
use anyhow::Result;
use behaviour::{DhtBehaviour, DhtBehaviourEvent};
use cluster::NodeIdentity;
use futures::StreamExt;
use libp2p::core::Transport;
use libp2p::core::transport::upgrade::Version;
use libp2p::swarm::dial_opts::{DialOpts, PeerCondition};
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
fn name_lookup() -> Result<(dns::ResolverConfig, dns::ResolverOpts)> {
    let (config, mut options) = hickory_resolver::system_conf::read_system_conf()?;
    options.positive_max_ttl = Some(Duration::ZERO);
    options.negative_max_ttl = Some(Duration::ZERO);
    Ok((config, options))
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

    // Load pre-shared key for private network encryption, if configured.
    // When PSK is set, we wrap TCP with PnetConfig (XSalsa20) and skip QUIC
    // (pnet only supports TCP-based transports).
    let cluster_psk = config.load_psk()?;
    let names = name_lookup()?;

    let mut swarm = if let Some(cluster_psk) = cluster_psk {
        let psk = PreSharedKey::new(cluster_psk.bytes());
        info!(
            "Cluster PSK enabled — fingerprint: {} (QUIC disabled, TCP wrapped with XSalsa20)",
            psk.fingerprint()
        );
        let pnet_config = PnetConfig::new(psk);

        // yamux 0.14 requires a connection's receive window (1 GiB, which libp2p-yamux 0.48 does
        // not let us raise) to hold 256 KiB per stream, so 4096 is the most it accepts: 8192, the
        // limit under yamux 0.12, panics when the connection is set up.
        let mut yamux_config = yamux::Config::default();
        yamux_config.set_max_num_streams(YAMUX_MAX_STREAMS);

        SwarmBuilder::with_existing_identity(keypair)
            .with_tokio()
            .with_other_transport(|kp| {
                let tcp_transport =
                    tcp::tokio::Transport::new(tcp::Config::default().nodelay(true))
                        .and_then(move |socket, _| pnet_config.handshake(socket));
                Ok(tcp_transport
                    .upgrade(Version::V1Lazy)
                    .authenticate(noise::Config::new(kp)?)
                    .multiplex(yamux_config.clone()))
            })?
            .with_dns_config(names.0, names.1)
            .with_behaviour(|_key| Ok(behaviour))?
            .with_swarm_config(|c| {
                c.with_idle_connection_timeout(IDLE_CONNECTION_TIMEOUT)
                    .with_max_negotiating_inbound_streams(2048)
            })
            .build()
    } else {
        SwarmBuilder::with_existing_identity(keypair)
            .with_tokio()
            .with_tcp(
                tcp::Config::default().nodelay(true),
                noise::Config::new,
                || {
                    let mut config = yamux::Config::default();
                    config.set_max_num_streams(YAMUX_MAX_STREAMS);
                    config
                },
            )?
            .with_quic()
            .with_dns_config(names.0, names.1)
            .with_behaviour(|_key| Ok(behaviour))?
            .with_swarm_config(|c| {
                c.with_idle_connection_timeout(IDLE_CONNECTION_TIMEOUT)
                    .with_max_negotiating_inbound_streams(2048)
            })
            .build()
    };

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
    swarm.listen_on(address.clone())?;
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
        let mut lost = LostPeerRedial::default();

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
                    lost.observe(&event);
                    redial.observe(&event, &swarm);
                    handle_swarm_event(event, &mut metrics, &event_tx, &mut swarm, &mut peer_book);
                }
                _ = tokio::time::sleep_until(lost.next_due()), if lost.has_peers() => {
                    lost.redial_due(&mut swarm);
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

/// Redials the seeds while the node has no peer at all.
///
/// Seeds were dialed once, at startup. A node that came up before the seeds were listening —
/// three nodes started together — had every dial refused and stayed alone for good: nothing
/// else dials a node that is not itself a seed. Only a node with *no* connection redials: one
/// connected peer is enough for Kademlia to find the rest, and dialing a seed by address alone
/// while connected to it would open a duplicate connection.
///
/// From a fresh port, never the listening one that libp2p dials from by default. Two nodes started
/// together dial each other at once, between the same two listening ports, and when those dials
/// collide the system holds that pair of addresses for a while. macOS then refuses each redial
/// over it with "address already in use", which libp2p does not take as a reason to try another
/// port, and both nodes redial in step: they stayed apart for over a minute.
///
/// Nothing is due while a peer is connected: the start and the loss of the last peer set the first
/// check, and one that finds a peer sets no other.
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

    /// The last connection to the last peer closed. A check already due stands, with its backoff.
    fn observe(
        &mut self,
        event: &SwarmEvent<DhtBehaviourEvent>,
        swarm: &libp2p::Swarm<DhtBehaviour>,
    ) {
        if let SwarmEvent::ConnectionClosed {
            num_established: 0, ..
        } = event
            && self.due.is_none()
            && swarm.connected_peers().next().is_none()
        {
            self.check_in(SEED_REDIAL_FIRST);
        }
    }

    fn check(
        &mut self,
        swarm: &mut libp2p::Swarm<DhtBehaviour>,
        metrics: &mut SwarmRuntimeMetrics,
    ) {
        if swarm.connected_peers().next().is_some() {
            self.backoff = SEED_REDIAL_FIRST;
            self.due = None;
            return;
        }
        info!(
            seeds = self.seeds.len(),
            next_in_secs = self.backoff.as_secs(),
            "No connected peers; redialing seed nodes"
        );
        for addr in &self.seeds {
            let opts = DialOpts::unknown_peer_id()
                .address(addr.clone())
                .allocate_new_port()
                .build();
            if let Err(e) = swarm.dial(opts) {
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

/// Redials peers this node has lost, until a connection to each is back.
///
/// The seed redial covers a node with no peers at all. A node that loses one peer and keeps
/// another — the lost one frozen, or cut off from this node alone — has nothing that dials it
/// again: seeds are not redialed while any peer is connected, and Kademlia raises no event for a
/// peer it already knows. Dialed by peer id, so Kademlia supplies the addresses it holds, and
/// only when not connected or dialing, so a dial left hanging on a frozen peer is not stacked on:
/// it completes when the peer resumes. From a fresh port, as [`SeedRedial`] does and why.
#[derive(Default)]
struct LostPeerRedial {
    peers: HashMap<PeerId, (Duration, tokio::time::Instant)>,
}

impl LostPeerRedial {
    fn has_peers(&self) -> bool {
        !self.peers.is_empty()
    }

    fn next_due(&self) -> tokio::time::Instant {
        self.peers
            .values()
            .map(|(_, due)| *due)
            .min()
            .unwrap_or_else(|| tokio::time::Instant::now() + SEED_REDIAL_MAX)
    }

    /// Start tracking a peer whose last connection closed; stop once one is established.
    fn observe(&mut self, event: &SwarmEvent<DhtBehaviourEvent>) {
        match event {
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established: 0,
                ..
            } => {
                self.peers.insert(
                    *peer_id,
                    (
                        SEED_REDIAL_FIRST,
                        tokio::time::Instant::now() + SEED_REDIAL_FIRST,
                    ),
                );
            }
            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                self.peers.remove(peer_id);
            }
            _ => {}
        }
    }

    fn redial_due(&mut self, swarm: &mut libp2p::Swarm<DhtBehaviour>) {
        let now = tokio::time::Instant::now();
        for (peer, (backoff, due)) in self.peers.iter_mut() {
            if *due > now {
                continue;
            }
            if swarm.is_connected(peer) {
                continue;
            }
            let opts = DialOpts::peer_id(*peer)
                .condition(PeerCondition::DisconnectedAndNotDialing)
                .allocate_new_port()
                .build();
            match swarm.dial(opts) {
                Ok(()) => debug!(%peer, next_in_secs = backoff.as_secs(), "Redialing lost peer"),
                Err(e) => debug!(%peer, error = %e, "Lost-peer redial not started"),
            }
            *due = now + *backoff;
            *backoff = (*backoff * 2).min(SEED_REDIAL_MAX);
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

            // Dial the peer to establish connection for Kameo actor communication
            // Skip self-dialing
            if peer != *swarm.local_peer_id() {
                if let Some(addr) = select_preferred_address(&addr_vec) {
                    // Only when not already connected or dialing: every routing update used to
                    // open another connection to a peer we already had — four or five per peer
                    // on first contact, each one re-running identify and discovery.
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
            } else {
                debug!("Skipping self-dial to local peer: {}", peer);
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

    /// Redials leave from a port of their own: the listening port, where a plain dial starts, can
    /// be refused for the pair of addresses it makes with the peer's.
    #[tokio::test]
    async fn redials_do_not_leave_from_the_listening_port() {
        /// The port the next connection to `seed` comes from, with `swarm` driven meanwhile.
        async fn dialed_from(
            swarm: &mut libp2p::Swarm<DhtBehaviour>,
            seed: &tokio::net::TcpListener,
        ) -> u16 {
            let accepted = async {
                loop {
                    select! {
                        accepted = seed.accept() => break accepted.expect("accept").1.port(),
                        _ = swarm.select_next_some() => {}
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), accepted)
                .await
                .expect("the seed is dialed")
        }

        let mut swarm = dht_swarm();
        listen(&mut swarm, "/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .expect("listen");
        let own = swarm
            .listeners()
            .flat_map(|address| address.iter())
            .find_map(|part| match part {
                libp2p::multiaddr::Protocol::Tcp(port) => Some(port),
                _ => None,
            })
            .expect("a TCP port");
        // Accepts and never answers, so the swarm stays without a peer.
        let seed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("seed");
        let addr: Multiaddr = format!("/ip4/127.0.0.1/tcp/{}", seed.local_addr().unwrap().port())
            .parse()
            .unwrap();

        swarm.dial(addr.clone()).expect("dial");
        assert_eq!(dialed_from(&mut swarm, &seed).await, own, "a plain dial");

        SeedRedial::new(vec![addr.clone()]).check(&mut swarm, &mut SwarmRuntimeMetrics::default());
        assert_ne!(dialed_from(&mut swarm, &seed).await, own, "a seed redial");

        let peer = PeerId::random();
        swarm.behaviour_mut().kademlia.add_address(&peer, addr);
        let mut lost = LostPeerRedial::default();
        lost.peers
            .insert(peer, (SEED_REDIAL_FIRST, tokio::time::Instant::now()));
        lost.redial_due(&mut swarm);
        assert_ne!(dialed_from(&mut swarm, &seed).await, own, "a lost peer's");
    }

    fn dht_swarm() -> libp2p::Swarm<DhtBehaviour> {
        let keypair = Keypair::generate_ed25519();
        let behaviour = DhtBehaviour::new(
            PeerId::from(keypair.public()),
            Some(libp2p::kad::Mode::Server),
            keypair.public(),
            1024 * 1024,
            5,
        )
        .expect("behaviour");
        SwarmBuilder::with_existing_identity(keypair)
            .with_tokio()
            .with_tcp(
                tcp::Config::default(),
                noise::Config::new,
                yamux::Config::default,
            )
            .expect("transport")
            .with_behaviour(|_| Ok(behaviour))
            .expect("swarm")
            .build()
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

        let there_peer = *there.local_peer_id();
        let met_and_lost = async {
            loop {
                select! {
                    event = here.select_next_some() => {
                        redial.observe(&event, &here);
                        match event {
                            SwarmEvent::ConnectionEstablished { .. } => {
                                redial.check(&mut here, &mut metrics);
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
        assert!(redial.due.is_some(), "the last peer is gone");
        assert_eq!(redial.backoff, SEED_REDIAL_FIRST);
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
            let dial = DialOpts::unknown_peer_id()
                .address(at.clone())
                .allocate_new_port()
                .build();
            there.dial(dial).expect("dial");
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
