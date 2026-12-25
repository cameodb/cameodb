//! Distributed CameoDB Implementation Using Kameo Actors
//!
//! This module implements distributed functionality for CameoDB using Kameo's
//! actor system with remote capabilities. It provides cluster bootstrap,
//! actor registration, and distributed routing functionality.

use anyhow::Result;
use kameo::Reply;
use std::collections::HashMap;
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::ClusterConfig;
use crate::swarm::{self, CoordinatorEvent, SwarmRuntimeHandle, SwarmStartup};

/// Distributed cluster manager for CameoDB nodes
#[derive(Debug)]
pub struct DistributedCluster {
    /// Local node configuration
    pub cluster_config: ClusterConfig,
    /// The node's libp2p key, loaded once at startup with the identity derived from it.
    keypair: libp2p::identity::Keypair,
    /// Map of known remote nodes
    pub peer_nodes: HashMap<Uuid, NodeInfo>,
    /// Local node identity
    pub local_node_id: Uuid,
    /// Local node name (3-char Base36)
    pub local_node_name: String,
    /// Handle to the running swarm runtime (if started)
    swarm_handle: Option<SwarmRuntimeHandle>,
    /// Count of successful bootstrap peer connections
    bootstrap_successes: u64,
    /// Count of dial/connect failures
    dial_failures: u64,
    ping_failures: u64,
    /// Count of routing table update events
    routing_updates: u64,
    /// Kameo remote messaging max size in bytes (derived from max_record_size_mb)
    remote_message_size_bytes: usize,
    /// Kameo remote messaging timeout in seconds
    remote_timeout_secs: u64,
}

/// Information about a peer node in the cluster
#[derive(Debug, Clone)]
pub struct NodeInfo {
    /// Unique node identifier
    pub node_id: Uuid,
    /// Human-readable node name (3-char Base36)
    pub node_name: Option<String>,
    /// Node's cluster address
    pub address: String,
    /// Node status (Connected, Disconnected, etc.)
    pub status: NodeStatus,
    /// Number of active shards on this node
    pub shard_count: usize,
}

impl NodeInfo {
    /// Format node identity as "NAME (UUID)" for human-readable display
    pub fn format_identity(&self) -> String {
        if let Some(name) = &self.node_name {
            format!("{} ({})", name, self.node_id)
        } else {
            self.node_id.to_string()
        }
    }
}

/// Status of a node in the cluster
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStatus {
    Connected,
    Disconnected,
}

impl DistributedCluster {
    /// Create a new distributed cluster manager
    pub fn new(
        cluster_config: ClusterConfig,
        local_node_id: Uuid,
        local_node_name: String,
        keypair: libp2p::identity::Keypair,
        remote_message_size_bytes: usize,
        remote_timeout_secs: u64,
    ) -> Self {
        Self {
            cluster_config,
            keypair,
            peer_nodes: HashMap::new(),
            local_node_id,
            local_node_name,
            swarm_handle: None,
            bootstrap_successes: 0,
            dial_failures: 0,
            ping_failures: 0,
            routing_updates: 0,
            remote_message_size_bytes,
            remote_timeout_secs,
        }
    }

    /// Expose swarm handle for coordinator shutdown hooks
    pub fn swarm_handle(&self) -> Option<SwarmRuntimeHandle> {
        self.swarm_handle.clone()
    }

    /// Initialize the distributed swarm runtime and return the peer identity
    pub async fn init_swarm(
        &mut self,
    ) -> Result<(String, Option<UnboundedReceiver<CoordinatorEvent>>)> {
        // Standalone gets a placeholder swarm — nothing binds the cluster port — so
        // announcing one would name a socket that was never opened.
        if self.cluster_config.enabled {
            info!(
                node_id = %self.local_node_id,
                cluster_name = %self.cluster_config.cluster_name,
                port = %self.cluster_config.cluster_port,
                "Initializing kameo distributed swarm"
            );
        }

        // Initialize distributed swarm for peer communication
        let SwarmStartup {
            peer_id,
            listen_addr,
            bootstrap_peer_count,
            runtime,
            events,
        } = swarm::init_distributed_swarm(
            &self.cluster_config,
            self.local_node_id,
            self.keypair.clone(),
            self.remote_message_size_bytes,
            self.remote_timeout_secs,
        )
        .await?;

        self.swarm_handle = Some(runtime);
        self.bootstrap_successes += bootstrap_peer_count as u64;

        if self.cluster_config.enabled {
            info!("🌐 Kameo Distributed Framework Ready:");
            info!("  📡 Cluster Port: {}", self.cluster_config.cluster_port);
            info!("  🔍 Discovery: Kademlia DHT");
            info!("  🏷️  Cluster Name: {}", self.cluster_config.cluster_name);
            info!("  🎧 Listen Address: {}", listen_addr);
            info!("  🚀 Bootstrap Peers Connected: {}", bootstrap_peer_count);
        }

        Ok((peer_id.to_string(), events))
    }

    /// Discover and connect to peer nodes in the cluster
    pub async fn discover_peers(&mut self) -> Result<Vec<NodeInfo>> {
        info!(
            "🔍 Discovering peer nodes in cluster '{}'",
            self.cluster_config.cluster_name
        );

        // Discovery is now event-driven via Kademlia DHT.
        // The swarm runtime automatically handles:
        // 1. Bootstrapping via Identify protocol (adds peers to DHT)
        // 2. DHT RoutingUpdated events (triggers dialing)
        // 3. PeerDiscovered events (updates peer_nodes map)

        // Return currently known connected peers
        let known_peers: Vec<NodeInfo> = self.peer_nodes.values().cloned().collect();

        info!("✅ Known connected peer nodes: {}", known_peers.len());
        Ok(known_peers)
    }

    /// Record a routing table update event from the swarm.
    pub fn routing_updated(&mut self) {
        self.routing_updates = self.routing_updates.saturating_add(1);
    }

    /// Record a peer discovery/update event.
    pub fn peer_discovered(&mut self, node_id: Uuid, address: String) {
        self.peer_discovered_with_name(node_id, address, None);
    }

    /// Record a peer discovery/update event with optional node name.
    pub fn peer_discovered_with_name(
        &mut self,
        node_id: Uuid,
        address: String,
        node_name: Option<String>,
    ) {
        let entry = self.peer_nodes.entry(node_id).or_insert(NodeInfo {
            node_id,
            node_name: node_name.clone(),
            address: address.clone(),
            status: NodeStatus::Connected,
            shard_count: 0,
        });
        // Update node name if provided
        if let Some(name) = node_name {
            entry.node_name = Some(name);
        }
        // Prefer the newer address only if it differs from the current one to track last-good
        if entry.address != address {
            entry.address = address;
        }
        entry.status = NodeStatus::Connected;
    }

    /// Record a peer lost/disconnected event.
    pub fn peer_lost(&mut self, node_id: Uuid) {
        if let Some(node) = self.peer_nodes.get_mut(&node_id) {
            node.status = NodeStatus::Disconnected;
        }
    }

    /// Increment dial failure counter (to be called by swarm hooks).
    pub fn dial_failed(&mut self) {
        self.dial_failures = self.dial_failures.saturating_add(1);
    }

    /// Increment the count of peer connections closed for failing a liveness ping.
    pub fn ping_failed(&mut self) {
        self.ping_failures = self.ping_failures.saturating_add(1);
    }

    /// Get cluster status and health information
    pub fn get_cluster_status(&self) -> ClusterStatus {
        let connected_nodes = self
            .peer_nodes
            .values()
            .filter(|node| node.status == NodeStatus::Connected)
            .count();

        let total_nodes = self.peer_nodes.len() + 1; // +1 for local node
        let active_nodes = connected_nodes + 1; // +1 for local node
        let missing_nodes = total_nodes.saturating_sub(active_nodes);

        let health = if missing_nodes == 0 {
            "green".to_string()
        } else if missing_nodes == 1 {
            "yellow".to_string()
        } else {
            "red".to_string()
        };

        let total_shards = self.peer_nodes.values().map(|node| node.shard_count).sum();

        ClusterStatus {
            cluster_name: self.cluster_config.cluster_name.clone(),
            health,
            total_nodes,
            connected_nodes: active_nodes,
            total_shards,
            active_shards: 0, // Will be overridden by coordinator
            cluster_enabled: self.cluster_config.enabled,
            dial_failures: self.dial_failures,
            ping_failures: self.ping_failures,
            bootstrap_successes: self.bootstrap_successes,
            routing_updates: self.routing_updates,
            nodes_not_ready: Vec::new(), // the coordinator knows the shard maps
        }
    }
}

impl Drop for DistributedCluster {
    fn drop(&mut self) {
        if let Some(handle) = self.swarm_handle.as_ref()
            && handle.is_running()
            && let Err(error) = handle.shutdown()
        {
            warn!(%error, "failed to signal swarm shutdown during drop");
        }
    }
}

/// Cluster health and status information
#[derive(Debug, Clone, Reply)]
pub struct ClusterStatus {
    pub cluster_name: String,
    pub health: String,
    pub total_nodes: usize,
    pub connected_nodes: usize,
    pub total_shards: usize,
    pub active_shards: usize,
    pub cluster_enabled: bool,
    pub dial_failures: u64,
    /// Peer connections closed because the peer stopped answering liveness pings.
    pub ping_failures: u64,
    pub bootstrap_successes: u64,
    pub routing_updates: u64,
    /// Members this node cannot work with yet, each with the reason.
    pub nodes_not_ready: Vec<NodeNotReady>,
}

/// A member of the cluster this node cannot work with yet.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeNotReady {
    pub node_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    pub reason: String,
}
