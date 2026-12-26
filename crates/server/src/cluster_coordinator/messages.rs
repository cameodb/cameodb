//! The coordinator wire types: every message the actor understands, the replies it
//! returns, and the snapshot it persists.

use kameo::Reply;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use cluster::ConsistentRing;
use storage::SchemaVersion;

/// Message to subscribe to topology (ring) updates.
///
/// A `watch` channel: it holds the latest ring, and a subscriber that falls behind reads the
/// newest one when it catches up. The bounded queue it replaced dropped the *newest* ring once
/// full — a subscriber stalled behind a busy mailbox kept routing on an older one until the
/// next change.
#[derive(Debug, Clone)]
pub struct SubscribeTopology {
    pub subscriber: tokio::sync::watch::Sender<Topology>,
}

/// The cluster as this node routes by it. The ring and what it lacks travel together, so a node
/// never takes its ring for whole while it still routes by the one before.
#[derive(Debug, Clone, Default)]
pub struct Topology {
    pub ring: ConsistentRing,
    /// `None` once every member's shards are on the ring.
    pub gap: Option<RingGap>,
}

/// Why this node's ring may lack a member's shards.
///
/// A member's map has arrived when the member itself said which shards it holds, none included,
/// or when the map saved by the last run names shards of its. Being connected says nothing: a
/// peer that stalls as it connects has given no map, and the ring goes on without its shards.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RingGap {
    /// Members that have not said which shards they hold, in id order.
    pub silent: Vec<Uuid>,
    /// Configured members this node has not met.
    pub unmet: usize,
}

impl std::fmt::Display for RingGap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut missing = Vec::new();
        if !self.silent.is_empty() {
            let nodes: Vec<String> = self.silent.iter().map(Uuid::to_string).collect();
            missing.push(format!("the shard map of node {}", nodes.join(", ")));
        }
        if self.unmet > 0 {
            missing.push(format!("{} configured node(s) it has not met", self.unmet));
        }
        // Before the coordinator's first word there is nothing to name.
        if missing.is_empty() {
            missing.push("the cluster's shard map".to_string());
        }
        write!(f, "still waiting for {}", missing.join(" and "))
    }
}

/// Message to initialize the distributed swarm.
#[derive(Debug, Clone)]
pub struct InitSwarm;

/// Message to gracefully shutdown the swarm.
#[derive(Debug, Clone)]
pub struct ShutdownSwarm;

/// Message to trigger peer discovery.
#[derive(Debug, Clone)]
pub struct DiscoverPeers;

/// Message to get the current cluster status.
#[derive(Debug, Clone)]
pub struct GetStatus;

/// Routing table update event from swarm.
#[derive(Debug, Clone)]
pub struct RoutingUpdated;

/// A peer connection failed a liveness ping and the swarm closed it.
#[derive(Debug, Clone)]
pub struct PeerUnresponsive {
    pub peer_id: String,
    pub error: String,
}

/// Dial/connect failure event from swarm.
#[derive(Debug, Clone)]
pub struct DialFailed {
    pub peer_id: Option<String>,
    pub error: String,
}

/// Peer discovered/updated event.
#[derive(Debug, Clone)]
pub struct PeerDiscovered {
    pub node_id: Uuid,
    pub address: String,
}

/// Peer lost/disconnected event.
#[derive(Debug, Clone)]
pub struct PeerLost {
    pub node_id: Uuid,
}

/// Metadata describing a shard and its owning node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShardMetadata {
    pub shard_id: Uuid,
    pub node_id: Uuid,
    pub vnode_tokens: Vec<u64>,
    pub storage_bytes: u64,
    pub document_count: u64,
}

/// Register or refresh local shards with the coordinator so assignments can be shared.
#[derive(Debug, Clone)]
pub struct RegisterLocalShards {
    pub node_id: Uuid,
    pub shards: Vec<ShardMetadata>,
}

/// Ask a node for its shard map, and which cluster it is of. One of 0.3 does not know it, and is
/// asked with [`GetShardAssignments`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetShardMap;

/// Get the current shard-to-node assignments. Asked by nodes of 0.3 as well.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetShardAssignments;

/// Which node owns each of these shards; one nobody claims is left out of the answer. Local only,
/// and for the shards at hand: the whole map carries every shard's ring positions.
#[derive(Debug, Clone)]
pub struct GetShardOwners(pub HashSet<Uuid>);

/// Response indicating where an operation should be routed.
#[derive(Debug, Clone, Reply)]
pub enum RoutingDecision {
    /// Handle locally on this node.
    Local,
    /// Forward to a remote node (node_id, peer_addr).
    Remote { node_id: Uuid, peer_addr: String },
    /// Broadcast to all nodes (scatter-gather).
    Broadcast,
    /// The owning node is known but lost — its last connection closed, or it stopped answering
    /// liveness pings. Answered at once rather than asked and waited on; its shards stay
    /// assigned to it, so nothing is routed elsewhere.
    Unavailable { node_id: Uuid },
}

/// Message to determine routing for an operation based on routing key.
#[derive(Debug, Clone)]
pub struct RouteOperation {
    pub routing_key: Option<String>,
    pub operation_type: OperationType,
}

/// Type of operation for routing decisions.
#[derive(Debug, Clone)]
pub enum OperationType {
    Read,
    Write,
}

/// Stub message to request bootstrap peer redial on connection failures.
/// Used for future resilience when remote shard lookup fails.
#[derive(Debug, Clone)]
pub struct RequestBootstrapRedial {
    pub reason: String,
}

/// The peers this node has discovered, connected or lost — what a forward needs to find a
/// peer's address by its id.
#[derive(Debug, Clone)]
pub struct GetKnownPeers;

/// Every node a broadcast has to hear from before its answer is whole: the discovered peers,
/// and the expected nodes — from the persisted snapshot or the shard map — not discovered yet,
/// reported as not connected so the merge counts them as nodes that did not answer.
#[derive(Debug, Clone)]
pub struct GetBroadcastPeers;

/// Response containing known peer information for broadcast.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownPeer {
    pub node_id: Uuid,
    pub node_name: Option<String>,
    pub address: String,
    /// `false` once the peer is lost. A search still counts it — as a node that did not answer
    /// — but does not wait on it.
    #[serde(default = "known_peer_connected")]
    pub connected: bool,
    /// Shards the shard map gives the peer: what an answer without it is missing.
    #[serde(default)]
    pub shards: usize,
}

fn known_peer_connected() -> bool {
    true
}

/// Message to set the local orchestrator reference
#[derive(Clone)]
pub struct SetLocalOrchestrator {
    pub orchestrator: kameo::actor::ActorRef<crate::node::NodeOrchestrator>,
    /// This node's shard stores: what the coordinator reads to decide a join (see
    /// [`JoinRefused`]) without asking the orchestrator from inside its own handler.
    pub stores: Vec<std::sync::Arc<storage::HybridStore>>,
    /// This node's edited MCP texts and answer shapes, which its peers' are compared with.
    pub system_store: std::sync::Arc<crate::system_store::SystemStore>,
}

/// A member refused to take the receiver's shards into its ring: the cluster holds an index,
/// and a node that brings shards the cluster has never known would take key ranges from it
/// while no document moves — a later write of an existing id would land on the new shard and
/// leave the old copy where it was (ROADMAP V1). Sent on every connection, until it is answered:
/// told once, a refused node that was started again joined. A member that leaves the receiver out
/// on another's word ([`NodesRefused`]) passes the refusal on.
///
/// The receiver stops only if it is a newcomer. A node that belongs to a cluster, or holds
/// documents of its own, has met another cluster and goes on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRefused {
    /// The node that says it.
    pub by: Uuid,
    pub reason: String,
    /// The cluster `by` belongs to; not said by 0.3.
    #[serde(default)]
    pub cluster_id: Option<Uuid>,
    /// The index it refuses on; not said by 0.3.
    #[serde(default)]
    pub on: Option<HeldIndex>,
}

/// An index, and the version of its schema that a node holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldIndex {
    pub index: String,
    pub version: u64,
}

impl SchemaVersion for HeldIndex {
    fn version(&self) -> u64 {
        self.version
    }
    fn records_drop(&self) -> bool {
        false
    }
}

/// Asked by a newcomer that `cluster_id` refused on this index: is its drop on record there?
/// (AA26)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasDropped {
    pub on: HeldIndex,
    pub cluster_id: Uuid,
}

impl std::fmt::Display for JoinRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// The nodes the sender refused (V1), for a member that holds no index to leave out as well.
///
/// A refusal rests on an index being held, and not every member holds each one: an index made by
/// a write is on the members its documents went to. One that held none took the refused node in
/// (AA23).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodesRefused {
    pub by: Uuid,
    pub nodes: Vec<Uuid>,
    /// The index the sender refused them on.
    pub on: HeldIndex,
}

/// What this node has to tell its peers of the nodes it refused; `None` when there is nothing, or
/// when it holds no index itself and so refuses nobody. Local only.
#[derive(Debug, Clone)]
pub(crate) struct GetRefusals;

/// An index deletion across all nodes: what [`delete_index_cluster`](super::delete_index_cluster)
/// is asked to do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteIndexCluster {
    pub index: String,
    pub delete_schema: bool,
}

/// Ask the coordinator who a cluster-wide delete has to reach. Answered from its own state,
/// without waiting on anyone — see `delete_index_cluster` for why that matters.
#[derive(Debug, Clone)]
pub struct GetDeleteTargets;

/// The local orchestrator, the known peers and the pool to reach them, as the coordinator held
/// them when asked.
#[derive(Clone, Reply)]
pub struct DeleteTargets {
    pub local_orchestrator: Option<kameo::actor::ActorRef<crate::node::NodeOrchestrator>>,
    pub peers: Vec<KnownPeer>,
    pub pool: Option<std::sync::Arc<crate::remote_peer_pool::RemotePeerPool>>,
    pub system_store: Option<std::sync::Arc<crate::system_store::SystemStore>>,
    /// Where a peer that was not reached is noted, to be brought in line once it answers.
    pub(crate) links: super::link::PeerLinks,
}

/// An index new to the cluster was created on this node. Local only.
#[derive(Debug, Clone)]
pub(crate) struct IndexCreated;

/// This node has taken something from a peer that the others may not have: every peer is owed it.
/// The node it comes from may not reach them all. Local only.
#[derive(Debug, Clone)]
pub(crate) struct NewsHere(pub(crate) super::link::Debt);

/// The nodes the sender could not tell of an index's drop: the receiver, which has dropped it, is
/// to compare its schema records with theirs if it is connected to them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeersMissed(pub Vec<Uuid>);

/// A node's shard map, as the node says it itself: the answer to [`GetShardMap`]; and sent, by a
/// node that has taken the receiver in, to be merged there.
#[derive(Debug, Clone, Serialize, Deserialize, Reply)]
pub struct MergeRemoteShards {
    pub node_id: Uuid,
    pub node_name: String,
    pub shards: HashMap<Uuid, ShardMetadata>,
    /// Generation of the sender's cluster state (for deduplication)
    pub generation: u64,
    /// Checksum of all shard metadata (for quick comparison)
    pub shard_checksum: u64,
    /// The cluster the sender is a member of. Not said by a node that is still joining one, nor
    /// by 0.3.
    #[serde(default)]
    pub cluster_id: Option<Uuid>,
    /// The `cluster_name` the sender is configured with; not said by 0.3.
    #[serde(default)]
    pub cluster_name: Option<String>,
}

impl MergeRemoteShards {
    /// The map of a node of 0.3, which says its shards and nothing else.
    pub(crate) fn of_shards(node_id: Uuid, shards: HashMap<Uuid, ShardMetadata>) -> Self {
        Self {
            node_id,
            shards,
            // Its own push carries these.
            node_name: String::new(),
            generation: 0,
            shard_checksum: 0,
            cluster_id: None,
            cluster_name: None,
        }
    }
}

/// Asked by a node of 0.3 before it pushes its shard map.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryClusterState {
    pub node_id: Uuid,
    pub generation: u64,
    pub shard_checksum: u64,
}

/// Response to QueryClusterState with remote state info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterStateResponse {
    pub node_id: Uuid,
    pub generation: u64,
    pub shard_checksum: u64,
    pub needs_full_sync: bool,
}

/// A connected peer's shard map, as it answered [`GetShardMap`]. Local only: sent by the exchange
/// that asked for it, and answered with what to send back.
#[derive(Debug, Clone)]
pub struct PeerShardMap(pub MergeRemoteShards);

/// Why a peer that gave its shard map is not a member here.
#[derive(Debug, Clone)]
pub enum LeftOut {
    /// It is told so.
    Told(JoinRefused),
    /// It is of a cluster with another name, which it sees by itself: told that it was refused, a
    /// new node would stop.
    Untold,
}

impl std::fmt::Display for LeftOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Told(refusal) => refusal.fmt(f),
            Self::Untold => f.write_str("it is configured for a cluster of another name"),
        }
    }
}

// ============================================================================
// Actor Definition
// ============================================================================
