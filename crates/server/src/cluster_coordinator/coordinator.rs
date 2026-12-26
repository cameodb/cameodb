//! The `ClusterCoordinator` actor: owns the `DistributedCluster` and answers every
//! message in `messages.rs`.

use super::*;

use anyhow::Result;
use kameo::actor::RemoteActorRef;
use kameo::message::{Context, Message};
use kameo::{Actor, RemoteActor, remote_message};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::task;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use super::link::{Debt, PeerLinks};
use crate::remote_peer_pool::RemotePeerPool;

use crate::cluster_state::{
    ClusterStateStore, PersistedClusterConfig, PersistedClusterTopology, current_timestamp,
};
use crate::cluster_state_machine::ClusterState;
use crate::distributed::{ClusterStatus, DistributedCluster, NodeInfo, NodeNotReady, NodeStatus};
use crate::swarm::CoordinatorEvent;
use cluster::{ConsistentRing, NodeIdentity};

/// Actor that owns the DistributedCluster instance and coordinates cluster operations.
#[derive(Actor, RemoteActor)]
pub struct ClusterCoordinator {
    pub(crate) cluster: DistributedCluster,
    pub(crate) shard_assignments: HashMap<Uuid, ShardMetadata>,
    pub(crate) ring: ConsistentRing,

    // State management
    pub(crate) state: ClusterState,
    /// Authoritative registry of all known cluster nodes (active or disconnected)
    pub(crate) expected_nodes: HashMap<Uuid, NodeInfo>,
    pub(crate) generation: u64,
    pub(crate) state_store: Option<Arc<ClusterStateStore>>,

    /// Reference to local orchestrator for coordinated operations
    pub(crate) local_orchestrator: Option<kameo::actor::ActorRef<crate::node::NodeOrchestrator>>,

    // Track expected shards from snapshot for reconciliation
    pub(crate) expected_shards: HashMap<Uuid, ShardMetadata>,

    // Subscribers for topology updates
    pub(crate) topology_subscribers: Vec<tokio::sync::watch::Sender<Topology>>,
    /// What the subscribers were last told the ring lacks.
    told_gap: Option<RingGap>,
    /// What this node owes each peer, and the tasks that settle it.
    pub(crate) links: PeerLinks,
    /// Peers that said themselves, since this node started, which shards they hold.
    pub(crate) mapped_nodes: std::collections::HashSet<Uuid>,
    /// Cancels every task this coordinator spawned to talk to a peer. Fired before the swarm
    /// stops: see [`ClusterCoordinator::spawn_peer_task`].
    pub(crate) peer_tasks: tokio_util::sync::CancellationToken,

    /// The generation last handed to the snapshot writer, so an unchanged one is not written
    /// again.
    pub(crate) last_queued_generation: u64,
    /// Feeds the one task that writes snapshots, started with the first one: see
    /// [`ClusterCoordinator::persist_snapshot`].
    pub(crate) snapshot_writer: Option<tokio::sync::watch::Sender<Option<Arc<PendingSnapshot>>>>,

    /// This node's shard stores, set with the local orchestrator: read to decide a join. Weak,
    /// because shutdown releases a store's files only when the orchestrator's handle is the
    /// last; a strong one here kept every store open past the shutdown that reported it closed.
    pub(crate) local_stores: Vec<std::sync::Weak<storage::HybridStore>>,
    /// What this node holds of the edited texts and answer shapes.
    pub(crate) system_store: Option<Arc<crate::system_store::SystemStore>>,
    /// Nodes whose shards are refused (V1), each with who refused it: this node, or the member
    /// that said so ([`NodesRefused`]). Kept out of the ring and the node registry, and told on
    /// every connection — see [`PeerShardMap`]. None of them has a shard in `shard_assignments`.
    pub(crate) refused_nodes: HashMap<Uuid, Uuid>,

    /// Shared pool of cached RemoteActorRef handles for avoiding repeated lookups
    pub(crate) remote_peer_pool: Option<Arc<RemotePeerPool>>,
}

impl ClusterCoordinator {
    /// Create a new ClusterCoordinator wrapping the given DistributedCluster.
    pub fn new(cluster: DistributedCluster) -> Self {
        let mut expected_nodes = HashMap::new();
        // Add local node to expected nodes
        expected_nodes.insert(
            cluster.local_node_id,
            NodeInfo {
                node_id: cluster.local_node_id,
                node_name: Some(cluster.local_node_name.clone()),
                address: format!("0.0.0.0:{}", cluster.cluster_config.cluster_port),
                status: NodeStatus::Connected,
                shard_count: 0,
            },
        );

        let configured_nodes = cluster.cluster_config.cluster_nodes.len();
        let total_expected = configured_nodes.max(1); // At least the local node

        info!(
            generation = 1,
            expected_nodes = total_expected,
            configured_in_config = configured_nodes,
            "ClusterCoordinator: initialized"
        );

        let state = if total_expected == 1 {
            ClusterState::Active {
                generation: 1,
                active_nodes: 1,
                total_expected: 1,
            }
        } else {
            ClusterState::Degraded {
                active_nodes: 1,
                inactive_nodes: total_expected.saturating_sub(1),
            }
        };

        Self {
            cluster,
            shard_assignments: HashMap::new(),
            ring: ConsistentRing::new(),
            state,
            expected_nodes,
            generation: 1,
            state_store: None,
            local_orchestrator: None,
            expected_shards: HashMap::new(),
            topology_subscribers: Vec::new(),
            told_gap: None,
            links: PeerLinks::default(),
            mapped_nodes: std::collections::HashSet::new(),
            peer_tasks: tokio_util::sync::CancellationToken::new(),
            last_queued_generation: 0,
            snapshot_writer: None,
            remote_peer_pool: None,
            local_stores: Vec::new(),
            system_store: None,
            refused_nodes: HashMap::new(),
        }
    }

    /// Create ClusterCoordinator with persisted state for recovery
    /// Expected nodes from metadata are marked as Inactive until they send PeerDiscovered
    pub fn new_with_persisted_state(
        cluster: DistributedCluster,
        persisted: PersistedClusterTopology,
        state_store: Arc<ClusterStateStore>,
    ) -> Self {
        // Convert persisted nodes to expected_nodes map
        let mut expected_nodes: HashMap<Uuid, NodeInfo> = persisted
            .nodes
            .values()
            .map(|pn| {
                (
                    pn.node_id,
                    NodeInfo {
                        node_id: pn.node_id,
                        node_name: None, // Will be populated from peer discovery
                        address: pn.address.clone(),
                        status: crate::distributed::NodeStatus::Disconnected, // Start as Disconnected, wait for discovery
                        shard_count: pn.shard_count,
                    },
                )
            })
            .collect();

        // Ensure local node is always expected and Connected
        expected_nodes.insert(
            cluster.local_node_id,
            NodeInfo {
                node_id: cluster.local_node_id,
                node_name: None, // Local node name will be set separately
                address: format!("0.0.0.0:{}", cluster.cluster_config.cluster_port),
                status: crate::distributed::NodeStatus::Connected,
                shard_count: 0,
            },
        );

        let generation = persisted.config.generation;

        // Convert persisted shards to expected shard metadata for reconciliation
        let expected_shards: HashMap<Uuid, ShardMetadata> = persisted
            .shards
            .into_iter()
            .map(|(shard_id, ps)| {
                (
                    shard_id,
                    ShardMetadata {
                        shard_id: ps.shard_id,
                        node_id: ps.node_id,
                        vnode_tokens: ps.vnode_tokens,
                        storage_bytes: ps.storage_bytes,
                        document_count: ps.document_count,
                    },
                )
            })
            .collect();

        let configured_nodes = cluster.cluster_config.cluster_nodes.len();
        let discovered_nodes = expected_nodes.len();
        let total_expected = configured_nodes.max(discovered_nodes);
        let active_nodes = 1; // Only local node is initially connected
        let inactive_nodes = total_expected.saturating_sub(active_nodes);

        info!(
            generation,
            expected_nodes = total_expected,
            discovered_from_snapshot = discovered_nodes,
            configured_in_config = configured_nodes,
            expected_shards = expected_shards.len(),
            "ClusterCoordinator: restoring from persisted state"
        );

        // Start in state matching health rules
        let state = if inactive_nodes == 0 {
            ClusterState::Active {
                generation,
                active_nodes,
                total_expected,
            }
        } else if inactive_nodes == 1 {
            ClusterState::Degraded {
                active_nodes,
                inactive_nodes,
            }
        } else {
            ClusterState::Failed {
                reason: format!(
                    "Cluster restored with {}/{} nodes active ({} missing)",
                    active_nodes, total_expected, inactive_nodes
                ),
            }
        };

        // Rebuild ring from expected shards immediately
        let mut ring = ConsistentRing::new();
        for (shard_id, meta) in &expected_shards {
            let name: String = shard_id
                .simple()
                .to_string()
                .chars()
                .take(3)
                .collect::<String>();
            let identity = NodeIdentity {
                uuid: *shard_id,
                name,
                vnode_tokens: meta.vnode_tokens.clone(),
                keypair: None,
            };
            ring.add_node(&identity);
        }

        info!(
            ring_nodes = ring.len(), // This is actually vnode count, but Close enough for log
            "ClusterCoordinator: rebuilt ring from persisted state"
        );

        Self {
            cluster,
            shard_assignments: expected_shards.clone(), // Restore assignments
            ring,
            state,
            expected_nodes,
            generation,
            state_store: Some(state_store),
            local_orchestrator: None,
            expected_shards,
            topology_subscribers: Vec::new(),
            told_gap: None,
            links: PeerLinks::default(),
            mapped_nodes: std::collections::HashSet::new(),
            peer_tasks: tokio_util::sync::CancellationToken::new(),
            last_queued_generation: generation,
            snapshot_writer: None,
            remote_peer_pool: None,
            local_stores: Vec::new(),
            system_store: None,
            refused_nodes: HashMap::new(),
        }
    }

    /// Set the shared remote peer pool for cached actor ref lookups.
    pub fn set_remote_peer_pool(&mut self, pool: Arc<RemotePeerPool>) {
        pool.set_links(self.links.clone());
        self.remote_peer_pool = Some(pool);
    }

    /// Set the state store (used when creating without persisted state)
    pub fn set_state_store(&mut self, state_store: Arc<ClusterStateStore>) {
        self.state_store = Some(state_store);
    }

    /// Set cluster state (for testing or manual overrides)
    fn set_state(&mut self, state: ClusterState) {
        info!(old_state = ?self.state, new_state = ?state, "ClusterCoordinator: state transition");
        self.state = state;
        self.generation += 1;
    }

    /// Format node identity as "NAME (UUID)" for human-readable logging
    fn format_node_identity(&self, node_id: Uuid) -> String {
        if let Some(node_info) = self.expected_nodes.get(&node_id) {
            node_info.format_identity()
        } else if let Some(peer_info) = self.cluster.peer_nodes.get(&node_id) {
            peer_info.format_identity()
        } else {
            node_id.to_string()
        }
    }

    /// A checksum of the shard map, compared with a peer's to decide whether to send it.
    ///
    /// Compared across nodes, so it must come out the same on every build: xxh3 over a fixed
    /// byte layout, not `DefaultHasher`, whose output may change with the Rust release and made
    /// two nodes built apart disagree on every comparison. Shards in id order; per shard its id,
    /// owner, document count, bytes, then the token count and its vnode tokens.
    pub(crate) fn calculate_shard_checksum(&self) -> u64 {
        let mut hasher = xxhash_rust::xxh3::Xxh3::new();
        let mut shard_ids: Vec<_> = self.shard_assignments.keys().collect();
        shard_ids.sort();
        for shard_id in shard_ids {
            let meta = &self.shard_assignments[shard_id];
            hasher.update(shard_id.as_bytes());
            hasher.update(meta.node_id.as_bytes());
            hasher.update(&meta.document_count.to_le_bytes());
            hasher.update(&meta.storage_bytes.to_le_bytes());
            hasher.update(&(meta.vnode_tokens.len() as u64).to_le_bytes());
            for token in &meta.vnode_tokens {
                hasher.update(&token.to_le_bytes());
            }
        }
        hasher.digest()
    }

    /// Update local generation to match higher remote generation when data is identical
    fn sync_generation_if_needed(&mut self, remote_generation: u64, remote_checksum: u64) {
        let local_generation = self.generation;
        let local_checksum = self.calculate_shard_checksum();

        // If data is identical but remote has higher generation, update our generation
        if local_checksum == remote_checksum && remote_generation > local_generation {
            info!(
                old_generation = local_generation,
                new_generation = remote_generation,
                "Updating local generation to match remote (data identical)"
            );
            self.generation = remote_generation;
        }
    }

    /// Get current cluster state info for comparison
    fn get_cluster_state_info(&self) -> (u64, u64) {
        (self.generation, self.calculate_shard_checksum())
    }

    /// Hand the current cluster state to the snapshot writer, when its generation changed.
    ///
    /// One task writes every snapshot, in turn, and takes only the latest: a snapshot queued
    /// while another is being written replaces any still waiting. A blocking task per call, as
    /// before, let two writes race, so an older snapshot could commit after a newer one and the
    /// node restart on the older topology. A write that fails is logged; the next change writes
    /// the whole state again.
    pub(crate) fn persist_snapshot(&mut self) {
        if self.generation == self.last_queued_generation {
            return;
        }
        let Some(state_store) = &self.state_store else {
            return;
        };
        let snapshot = Arc::new(PendingSnapshot {
            config: PersistedClusterConfig {
                expected_nodes: self.expected_nodes.len(),
                generation: self.generation,
                last_stable_at: Some(current_timestamp()),
                cluster_name: self.cluster.cluster_config.cluster_name.clone(),
            },
            shards: self.shard_assignments.clone(),
            nodes: self.expected_nodes.clone(),
            ring: self.ring.clone(),
        });
        let writer = self.snapshot_writer.get_or_insert_with(|| {
            let (tx, rx) = tokio::sync::watch::channel(None);
            task::spawn(write_snapshots(Arc::clone(state_store), rx));
            tx
        });
        writer.send_replace(Some(snapshot));
        self.last_queued_generation = self.generation;
    }

    /// Tell the peer pool which peers are lost, so forwards to them are answered at once.
    /// Called wherever a peer's status can change.
    fn publish_lost_peers(&self) {
        if let Some(pool) = &self.remote_peer_pool {
            pool.set_lost_peers(
                self.cluster
                    .peer_nodes
                    .iter()
                    .filter(|(_, peer)| peer.status == NodeStatus::Disconnected)
                    .map(|(id, _)| *id)
                    .collect(),
            );
        }
    }

    /// Evaluate cluster state and transition if needed (reactive, message-driven).
    /// Called after PeerDiscovered/PeerLost to update cluster state.
    pub(crate) fn evaluate_and_transition_state(&mut self) {
        // First, sync expected_nodes with current peer connections and shard counts
        self.sync_expected_nodes();
        self.publish_lost_peers();

        // Count currently connected peers + local node
        let active_nodes = self
            .expected_nodes
            .values()
            .filter(|n| n.status == crate::distributed::NodeStatus::Connected)
            .count();

        let configured_nodes = self.cluster.cluster_config.cluster_nodes.len();
        let discovered_nodes = self.expected_nodes.len();
        let total_expected = configured_nodes.max(discovered_nodes);

        let inactive_nodes = total_expected.saturating_sub(active_nodes);

        // Determine the target state based on health rules
        let target_state = if inactive_nodes == 0 {
            ClusterState::Active {
                generation: self.generation,
                active_nodes,
                total_expected,
            }
        } else if inactive_nodes == 1 {
            ClusterState::Degraded {
                active_nodes,
                inactive_nodes,
            }
        } else {
            ClusterState::Failed {
                reason: format!(
                    "Cluster failed: {}/{} nodes active ({} missing)",
                    active_nodes, total_expected, inactive_nodes
                ),
            }
        };

        // Only transition if the state variant OR internal counts have changed
        if self.state != target_state {
            self.set_state(target_state);
        }
        self.tell_changed_gap();
    }

    /// `nodes` as the other actors are told of them, each with the shards the map gives it. Less
    /// the nodes this one refused (V1), which are not of its cluster: asked still, one that had
    /// gone failed every search's count of the nodes and every canvass for a new index (AA22).
    fn known_peers<'a>(&self, nodes: impl Iterator<Item = &'a NodeInfo>) -> Vec<KnownPeer> {
        let mut shards: HashMap<Uuid, usize> = HashMap::new();
        for meta in self.shard_assignments.values() {
            *shards.entry(meta.node_id).or_default() += 1;
        }
        nodes
            .filter(|info| !self.refused_nodes.contains_key(&info.node_id))
            .map(|info| KnownPeer {
                node_id: info.node_id,
                node_name: info.node_name.clone(),
                address: info.address.clone(),
                connected: info.status == NodeStatus::Connected,
                shards: shards.get(&info.node_id).copied().unwrap_or(0),
            })
            .collect()
    }

    /// Every other member of the cluster: the discovered peers, then each expected node not
    /// discovered yet, as not connected.
    ///
    /// A node restarting knows the cluster from its snapshot before it has rediscovered it.
    /// Reaching the discovered peers alone, a search on it skipped a peer it had not met again
    /// and answered 5 of 9 shards as `failed: 0` — a partial answer claiming to be whole (ROADMAP
    /// OB25) — and a delete said an index was gone everywhere while that peer still held it.
    fn members(&self) -> Vec<KnownPeer> {
        let local = self.cluster.local_node_id;
        let peer_nodes = &self.cluster.peer_nodes;
        let undiscovered = self
            .expected_nodes
            .values()
            .filter(|node| node.node_id != local && !peer_nodes.contains_key(&node.node_id));
        let mut peers = self.known_peers(peer_nodes.values());
        peers.extend(
            self.known_peers(undiscovered)
                .into_iter()
                .map(|peer| KnownPeer {
                    connected: false,
                    ..peer
                }),
        );
        peers
    }

    /// Sync expected_nodes registry with current peer connections and shard counts
    fn sync_expected_nodes(&mut self) {
        // 1. Calculate authoritative shard counts from assignments
        let mut shard_counts: HashMap<Uuid, usize> = HashMap::new();
        for meta in self.shard_assignments.values() {
            *shard_counts.entry(meta.node_id).or_default() += 1;
        }

        // 2. Configured addresses carry no node id; those nodes are added on Identify, as peers.

        // 3. Update/Add nodes from shard assignments (discovery via data)
        for &node_id in shard_counts.keys() {
            self.expected_nodes
                .entry(node_id)
                .or_insert_with(|| NodeInfo {
                    node_id,
                    node_name: None,
                    address: String::new(),
                    status: NodeStatus::Disconnected,
                    shard_count: 0,
                });
        }

        // 4. Sync from peer_nodes (active connections), less the nodes this one refused (V1):
        // counted, one would keep the cluster degraded once it has gone.
        for (node_id, peer_info) in &self.cluster.peer_nodes {
            if self.refused_nodes.contains_key(node_id) {
                continue;
            }
            self.expected_nodes
                .entry(*node_id)
                .and_modify(|n| {
                    n.status = peer_info.status;
                    n.address = peer_info.address.clone();
                    if peer_info.node_name.is_some() {
                        n.node_name = peer_info.node_name.clone();
                    }
                })
                .or_insert_with(|| peer_info.clone());
        }

        // 5. Ensure local node is correct
        let local_id = self.cluster.local_node_id;
        self.expected_nodes
            .entry(local_id)
            .and_modify(|n| {
                n.status = NodeStatus::Connected;
                n.node_name = Some(self.cluster.local_node_name.clone());
            })
            .or_insert_with(|| NodeInfo {
                node_id: local_id,
                node_name: Some(self.cluster.local_node_name.clone()),
                address: format!("0.0.0.0:{}", self.cluster.cluster_config.cluster_port),
                status: NodeStatus::Connected,
                shard_count: 0,
            });

        // 6. Update shard counts for ALL expected nodes
        for (node_id, node_info) in self.expected_nodes.iter_mut() {
            node_info.shard_count = shard_counts.get(node_id).copied().unwrap_or(0);

            // Mark as Disconnected if not in peer_nodes and not local
            if *node_id != local_id && !self.cluster.peer_nodes.contains_key(node_id) {
                node_info.status = NodeStatus::Disconnected;
            }
        }
    }

    pub(crate) fn decide_route(
        &self,
        routing_key: Option<String>,
        operation_type: OperationType,
    ) -> RoutingDecision {
        // operation_type reserved for future policy; currently unused
        let _ = operation_type;

        // Per-request, so `debug` rather than `info`: at the level operators actually run,
        // this line and the decision below were two formatted log writes on every write and
        // every search, plus a `{:?}` of the routing key.
        debug!(
            "RouteOperation: routing_key={:?}, ring_size={}, shard_assignments={}, expected_nodes={}",
            routing_key,
            self.ring.len(),
            self.shard_assignments.len(),
            self.expected_nodes.len()
        );

        if let Some(key) = routing_key {
            if let Some(shard_id) = self.route_for_key(&key) {
                if let Some(owner_node) = self.shard_owner(&shard_id) {
                    if owner_node == self.cluster.local_node_id {
                        debug!(%shard_id, "RouteOperation: routing locally by key");
                        return RoutingDecision::Local;
                    } else if self.peer_is_lost(&owner_node) {
                        // Asking a lost owner waits out a timeout per attempt — 20 s for a
                        // frozen one — and ends in the same "not now". Say it at once.
                        debug!(%shard_id, node = %owner_node, "RouteOperation: owner is lost");
                        return RoutingDecision::Unavailable {
                            node_id: owner_node,
                        };
                    } else if let Some(addr) = self.node_address(&owner_node) {
                        debug!(%shard_id, node = %owner_node, addr = %addr, "RouteOperation: routing remote by key");
                        return RoutingDecision::Remote {
                            node_id: owner_node,
                            peer_addr: addr,
                        };
                    } else {
                        // An owner on the ring this process never reached: a peer still
                        // joining, or an identity that will not return — a node rebuilt with
                        // an empty data directory comes back under a new one (OB27). A
                        // broadcast cannot reach it either, and a write refused there was a
                        // `500`; it is the same "not now" as a lost owner.
                        warn!(%shard_id, node = %owner_node, "RouteOperation: owner address unknown");
                        return RoutingDecision::Unavailable {
                            node_id: owner_node,
                        };
                    }
                } else {
                    error!(%shard_id, "RouteOperation: CRITICAL - shard found but owner unknown! This indicates inconsistent state.");
                    return RoutingDecision::Broadcast;
                }
            } else {
                warn!(
                    ring_size = self.ring.len(),
                    shard_assignments = self.shard_assignments.len(),
                    "RouteOperation: ring empty or no shard found for key - this may indicate incomplete shard registration"
                );

                // For single-node clusters, route locally instead of broadcasting
                // This handles cases where shards haven't been registered yet
                if self.expected_nodes.len() <= 1 {
                    debug!("RouteOperation: single-node cluster detected, routing locally");
                    return RoutingDecision::Local;
                }

                return RoutingDecision::Broadcast;
            }
        }

        // For single-node clusters, route locally instead of broadcasting
        // This handles operations without routing keys (like some admin operations)
        if self.expected_nodes.len() <= 1 {
            debug!("RouteOperation: single-node cluster with no routing key, routing locally");
            return RoutingDecision::Local;
        }

        debug!("RouteOperation: no routing_key provided, broadcasting");
        RoutingDecision::Broadcast
    }
}

impl Message<RegisterLocalShards> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: RegisterLocalShards,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        for shard in msg.shards.clone() {
            self.shard_assignments.insert(shard.shard_id, shard);
        }
        self.generation += 1;
        self.rebuild_ring();
        self.evaluate_and_transition_state();
        info!(
            node = %msg.node_id,
            total_assignments = self.shard_assignments.len(),
            "ClusterCoordinator: registered local shards"
        );

        // Persist snapshot after shard registration (debounced)
        self.persist_snapshot();

        // Shards are registered before the swarm starts, so normally there is no peer yet.
        self.links.owe_everyone(Debt::ShardMap);
    }
}

/// Remote message handler for GetShardAssignments to enable cross-node metadata exchange.
#[remote_message("cameo.coordinator.get_shard_assignments")]
impl Message<GetShardAssignments> for ClusterCoordinator {
    type Reply = std::collections::HashMap<Uuid, ShardMetadata>;

    async fn handle(
        &mut self,
        _msg: GetShardAssignments,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        debug!(
            shard_count = self.shard_assignments.len(),
            "ClusterCoordinator: GetShardAssignments (local or remote)"
        );
        self.shard_assignments.clone()
    }
}

impl Message<GetShardOwners> for ClusterCoordinator {
    type Reply = HashMap<Uuid, Uuid>;

    async fn handle(
        &mut self,
        GetShardOwners(shards): GetShardOwners,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        shards
            .into_iter()
            .filter_map(|shard| Some((shard, self.shard_assignments.get(&shard)?.node_id)))
            .collect()
    }
}

impl ClusterCoordinator {
    pub(crate) fn rebuild_ring(&mut self) {
        self.ring = ConsistentRing::new();
        for (shard_id, meta) in &self.shard_assignments {
            let name: String = shard_id.simple().to_string().chars().take(3).collect();
            let identity = NodeIdentity {
                uuid: *shard_id,
                name,
                vnode_tokens: meta.vnode_tokens.clone(),
                keypair: None,
            };
            self.ring.add_node(&identity);
        }
        self.tell_topology();
    }

    /// Tell the subscribers the ring, and what it lacks.
    fn tell_topology(&mut self) {
        self.told_gap = self.ring_gap();
        if !self.topology_subscribers.is_empty() {
            info!(
                subscriber_count = self.topology_subscribers.len(),
                "ClusterCoordinator: broadcasting topology update"
            );

            // Overwrites whatever the subscriber has not read yet: only the latest ring matters.
            // `send` fails only when the receiver is gone, which is the one reason to prune.
            let topology = Topology {
                ring: self.ring.clone(),
                gap: self.told_gap.clone(),
            };
            self.topology_subscribers
                .retain(|tx| tx.send(topology.clone()).is_ok());
        }
    }

    /// Tell the topology again when what the ring lacks changed and the ring itself did not: a
    /// member met, or one that holds no shards and has said so.
    fn tell_changed_gap(&mut self) {
        if self.ring_gap() != self.told_gap {
            self.tell_topology();
        }
    }

    /// The members that have not told this node which shards they hold — see [`RingGap`].
    fn silent_members(&self) -> Vec<&NodeInfo> {
        let owners: std::collections::HashSet<Uuid> = self
            .shard_assignments
            .values()
            .map(|meta| meta.node_id)
            .collect();
        let mut silent: Vec<&NodeInfo> = self
            .expected_nodes
            .values()
            .filter(|node| {
                node.node_id != self.cluster.local_node_id
                    && !owners.contains(&node.node_id)
                    && !self.mapped_nodes.contains(&node.node_id)
                    && !self.refused_nodes.contains_key(&node.node_id)
            })
            .collect();
        silent.sort_by_key(|node| node.node_id);
        silent
    }

    /// Whether a connection to `node` is open, as this node knows it.
    fn is_connected(&self, node: &Uuid) -> bool {
        self.cluster
            .peer_nodes
            .get(node)
            .is_some_and(|peer| peer.status == NodeStatus::Connected)
    }

    /// Count as refused each node that is gone and never said which shards it holds, while this
    /// node holds an index: no index is created before every member's map is known, so its shards
    /// would be refused (V1). A newcomer stops at the first refusal it is told, which can be before
    /// it has given its map to the other members. They went on waiting for it: no index could be
    /// created, and as it is saved with the members, not after a restart either (AA22).
    ///
    /// Should it come back, its map decides anew. Without an index it may be a member of a
    /// cluster being formed, and stays waited for (AA16).
    pub(crate) fn forget_lost_newcomers(&mut self) {
        let lost: Vec<Uuid> = self
            .silent_members()
            .into_iter()
            .map(|node| node.node_id)
            .filter(|node| !self.is_connected(node))
            .collect();
        if lost.is_empty() || self.live_index().is_none() {
            return;
        }
        for node in lost {
            info!(%node, "ClusterCoordinator: a node this one never knew left before it said which shards it holds; no longer waited for");
            self.expected_nodes.remove(&node);
            self.refused_nodes.insert(node, self.cluster.local_node_id);
        }
        self.links.owe_everyone(Debt::Refusals);
    }

    /// Leave out the nodes a member refused, and drop what this node took of them (AA23).
    ///
    /// Only where this node holds no index, and so had no ground to refuse them itself: one that
    /// holds an index goes by its own map, in which a node that the sender does not know may be a
    /// member with documents.
    pub(crate) fn leave_out(&mut self, refused: NodesRefused) {
        let NodesRefused { by, nodes, index } = refused;
        if !self.shard_assignments.values().any(|m| m.node_id == by) {
            warn!(%by, "ClusterCoordinator: a node that is no member named nodes to leave out; ignored");
            return;
        }
        if self.live_index().is_some() {
            debug!(%by, ?nodes, "ClusterCoordinator: a member refused nodes; this one holds an index and goes by its own map");
            return;
        }
        let mut dropped = false;
        for node in nodes {
            if node == self.cluster.local_node_id || self.refused_nodes.contains_key(&node) {
                continue;
            }
            self.refused_nodes.insert(node, by);
            let before = self.shard_assignments.len();
            self.shard_assignments
                .retain(|_, meta| meta.node_id != node);
            self.expected_shards.retain(|_, meta| meta.node_id != node);
            self.mapped_nodes.remove(&node);
            self.links.set_refused(node, true);
            let shards = before - self.shard_assignments.len();
            dropped |= self.expected_nodes.remove(&node).is_some() || shards > 0;
            info!(%node, %by, index, shards, "ClusterCoordinator: left out a node that a member refused (V1)");
            // The one that refused it may not be connected to it.
            if self.is_connected(&node) {
                self.pass_on(node, JoinRefused::new(by, node, &index));
            }
        }
        if dropped {
            self.generation += 1;
            self.rebuild_ring();
            self.evaluate_and_transition_state();
            self.persist_snapshot();
        }
    }

    /// Tell `node` that a member refused it. Tried once: should it not hear of it, it is named by
    /// health for as long as it stays.
    fn pass_on(&self, node: Uuid, refusal: JoinRefused) {
        let pool = self.remote_peer_pool.clone();
        self.spawn_peer_task(async move {
            let told = converse_with_coordinator(pool.as_ref(), node, |remote| async move {
                remote.ask(&refusal).await.map_err(|err| err.to_string())
            })
            .await;
            if let Err(reason) = told {
                debug!(%node, reason, "Not told that a member refused it");
            }
        });
    }

    /// The nodes health names, each with the reason: a member that has not said which shards it
    /// holds; a connected one that this node cannot find, or is not in sync with; and a node whose
    /// shards this one refused (V1), for as long as it stays connected. An empty newcomer stops
    /// when it is told, so one that stays holds documents: either it is a stranger with this
    /// cluster's name and key, or this node has lost its map of the cluster (AA20) and answers for
    /// its own shards alone, which was `green`.
    fn nodes_not_ready(&self) -> Vec<NodeNotReady> {
        let mut reasons: BTreeMap<Uuid, String> = self
            .links
            .out_of_sync()
            .into_iter()
            .filter(|(node, _)| !self.refused_nodes.contains_key(node))
            .collect();
        for node in self.silent_members() {
            let mut reason =
                "it has not said which shards it holds; no index is created until it does"
                    .to_string();
            if let Some(why) = reasons.get(&node.node_id) {
                reason = format!("{reason} ({why})");
            }
            reasons.insert(node.node_id, reason);
        }
        let refused = self.refused_nodes.iter();
        for (node, by) in refused.filter(|(node, _)| self.is_connected(node)) {
            let why = if *by == self.cluster.local_node_id {
                "it holds shards this node has never known, while this node holds an index".into()
            } else {
                format!("it holds shards that node {by} refused, which holds an index")
            };
            reasons.insert(
                *node,
                format!(
                    "{why}: they are left out, so searches here miss what they hold and writes \
                     here do not reach them"
                ),
            );
        }
        reasons
            .into_iter()
            .map(|(node_id, reason)| NodeNotReady {
                node_id,
                node_name: self
                    .expected_nodes
                    .get(&node_id)
                    .and_then(|node| node.node_name.clone()),
                reason,
            })
            .collect()
    }

    /// What this node's ring lacks, `None` when every member's shards are on it.
    pub(crate) fn ring_gap(&self) -> Option<RingGap> {
        let config = &self.cluster.cluster_config;
        if !config.enabled {
            return None;
        }
        let gap = RingGap {
            silent: self.silent_members().iter().map(|n| n.node_id).collect(),
            unmet: config
                .cluster_nodes
                .len()
                .saturating_sub(self.expected_nodes.len()),
        };
        (gap != RingGap::default()).then_some(gap)
    }

    /// Spawn a task that talks to a peer, and end it when the node starts shutting down.
    ///
    /// A peer ask still waiting when the swarm stops panics inside kameo 0.22: the swarm drops
    /// the reply channel and `ask` unwraps it (`request/ask.rs:1010`). Seen at shutdown, on an
    /// exchange spawned while the node was already going down. `ShutdownSwarm` cancels these
    /// before it stops the swarm, so a waiting task is dropped mid-await instead, and one spawned
    /// after that returns at once.
    pub(super) fn spawn_peer_task(
        &self,
        work: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let stop = self.peer_tasks.clone();
        task::spawn(async move {
            tokio::select! {
                biased;
                _ = stop.cancelled() => {}
                _ = work => {}
            }
        });
    }

    fn route_for_key(&self, key: &str) -> Option<Uuid> {
        self.ring.get_owner(key)
    }

    fn shard_owner(&self, shard_id: &Uuid) -> Option<Uuid> {
        self.shard_assignments.get(shard_id).map(|m| m.node_id)
    }

    /// A peer this node knew and has lost: its last connection closed, or it failed a ping.
    /// A node it has never heard of is not "lost" — that is the address-unknown case.
    fn peer_is_lost(&self, node_id: &Uuid) -> bool {
        self.cluster
            .peer_nodes
            .get(node_id)
            .is_some_and(|peer| peer.status == NodeStatus::Disconnected)
    }

    /// The first live index this node holds a schema for. A schema rather than a document,
    /// because a declared index has its schema on every member and its documents on some. One made
    /// by a write is on the members its documents went to, so the answer can differ from node to
    /// node: a member that refuses a node on it tells the others (AA23).
    fn live_index(&self) -> Option<String> {
        live_index_of(&self.local_stores.first()?.upgrade()?)
    }

    /// Whether any of this node's indexes holds a document. Unreadable counts as yes: the
    /// answer decides whether this node stops, and a node that cannot tell keeps running.
    pub(crate) fn holds_documents(&self) -> bool {
        // From the stored rows, not the search index: a write that is durable but not yet
        // committed to search is a document all the same.
        self.local_stores.iter().any(|store| {
            // A store already closed is a node shutting down: it is not told to stop again.
            let Some(store) = store.upgrade() else {
                return true;
            };
            store.schema_records().map_or(true, |records| {
                !store.damaged_indexes().is_empty()
                    || records
                        .iter()
                        .any(|record| store.document_count(&record.index).map_or(true, |n| n > 0))
            })
        })
    }

    /// Take out of `shards` those of every node this one has never known, when the cluster
    /// holds an index (ROADMAP V1). A node this one knows — a member restarting with its shards,
    /// its own snapshot's — is never refused, and nothing is refused while no index exists, so a
    /// fresh cluster forms as before.
    ///
    /// A member that holds no index has no ground to refuse, and one that does tells it whom to
    /// leave out (AA23). That word can come before the node does, or the node may never reach the
    /// member that would refuse it, so a node taken in is shown to the others, and any that refuses
    /// it says so. One left out on a member's word comes back on its own or on that member's, and on
    /// no other: two members told to leave it out could go on giving it back to each other.
    ///
    /// Answers what to tell `sender` when it is one of the refused. Any other one is told when
    /// this node takes its map from itself.
    pub(crate) fn refuse_unknown_owners(
        &mut self,
        sender: Uuid,
        shards: &mut HashMap<Uuid, ShardMetadata>,
    ) -> Option<JoinRefused> {
        let local = self.cluster.local_node_id;
        let mut unknown: std::collections::HashSet<Uuid> = shards
            .values()
            .map(|meta| meta.node_id)
            .filter(|owner| {
                *owner != local
                    && !self
                        .shard_assignments
                        .values()
                        .any(|known| known.node_id == *owner)
            })
            .collect();
        let index = if unknown.is_empty() {
            None
        } else {
            self.live_index()
        };
        let Some(index) = index else {
            let stays_out = |node: &Uuid| {
                let refused_by = self.refused_nodes.get(node);
                *node != sender && refused_by.is_some_and(|by| ![local, sender].contains(by))
            };
            shards.retain(|_, meta| !stays_out(&meta.node_id));
            unknown.retain(|node| !stays_out(node));
            for node in unknown.iter().chain([&sender]) {
                if self.refused_nodes.remove(node).is_some() {
                    self.links.set_refused(*node, false);
                }
            }
            if !unknown.is_empty() {
                self.links.owe_others(sender, Debt::ShardMap);
            }
            return None;
        };
        self.links.owe_everyone(Debt::Refusals);
        shards.retain(|_, meta| !unknown.contains(&meta.node_id));
        for owner in &unknown {
            self.expected_nodes.remove(owner);
            if self.refused_nodes.insert(*owner, local).is_none() {
                error!(node = %owner, index = %index, "ClusterCoordinator: refused a node that brings new shards (V1)");
            } else {
                debug!(node = %owner, "ClusterCoordinator: shards of a refused node left out again");
            }
        }
        unknown
            .contains(&sender)
            .then(|| JoinRefused::new(local, sender, &index))
    }

    fn node_address(&self, node_id: &Uuid) -> Option<String> {
        self.cluster
            .peer_nodes
            .get(node_id)
            .map(|n| n.address.clone())
    }
}

/// The first live index a shard's store holds a schema for.
pub(crate) fn live_index_of(store: &Arc<storage::HybridStore>) -> Option<String> {
    let records = store.schema_records().ok()?;
    records
        .into_iter()
        .find(|record| !record.dropped)
        .map(|record| record.index)
}

// ============================================================================
// Message Handlers
// ============================================================================

impl Message<SubscribeTopology> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: SubscribeTopology,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        info!("ClusterCoordinator: new topology subscriber registered");
        // Send the current topology immediately
        self.told_gap = self.ring_gap();
        let topology = Topology {
            ring: self.ring.clone(),
            gap: self.told_gap.clone(),
        };
        if msg.subscriber.send(topology).is_ok() {
            self.topology_subscribers.push(msg.subscriber);
        }
    }
}

impl Message<InitSwarm> for ClusterCoordinator {
    type Reply = Result<String>; // Returns peer_id on success

    async fn handle(
        &mut self,
        _msg: InitSwarm,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let self_ref = ctx.actor_ref();
        match self.cluster.init_swarm().await {
            Ok((peer_id, events)) => {
                // Standalone's peer id is random: reachable at nothing, different every boot.
                if self.cluster.cluster_config.enabled {
                    info!(peer_id = %peer_id, "ClusterCoordinator: swarm initialized");
                }

                if let Some(mut rx) = events {
                    let coordinator = self_ref.clone();

                    task::spawn(async move {
                        while let Some(event) = rx.recv().await {
                            match event {
                                CoordinatorEvent::RoutingUpdated { .. } => {
                                    if let Err(err) = coordinator.ask(RoutingUpdated).await {
                                        warn!(error = %err, "ClusterCoordinator: failed to forward routing update");
                                    }
                                }
                                CoordinatorEvent::PeerDiscovered { node_id, address } => {
                                    if let Err(err) =
                                        coordinator.ask(PeerDiscovered { node_id, address }).await
                                    {
                                        warn!(error = %err, "ClusterCoordinator: failed to forward peer discovered");
                                    }
                                }
                                CoordinatorEvent::PeerLost { node_id } => {
                                    if let Err(err) = coordinator.ask(PeerLost { node_id }).await {
                                        warn!(error = %err, "ClusterCoordinator: failed to forward peer lost");
                                    }
                                }
                                CoordinatorEvent::DialFailed { peer_id, error } => {
                                    if let Err(err) =
                                        coordinator.ask(DialFailed { peer_id, error }).await
                                    {
                                        warn!(error = %err, "ClusterCoordinator: failed to forward dial failed");
                                    }
                                }
                                CoordinatorEvent::PeerUnresponsive { peer_id, error } => {
                                    if let Err(err) =
                                        coordinator.ask(PeerUnresponsive { peer_id, error }).await
                                    {
                                        warn!(error = %err, "ClusterCoordinator: failed to forward peer unresponsive");
                                    }
                                }
                            }
                        }
                    });
                }

                Ok(peer_id)
            }
            Err(err) => {
                warn!(error = %err, "ClusterCoordinator: init_swarm failed");
                Err(err)
            }
        }
    }
}

impl Message<ShutdownSwarm> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        _msg: ShutdownSwarm,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // Before the swarm goes: a peer ask still waiting when it stops panics in kameo.
        self.peer_tasks.cancel();

        // `swarm_handle` is Some even in standalone, where it holds an inert handle for a
        // swarm that never started. `is_running()` is the predicate `Drop` already uses to
        // tell the two apart.
        if let Some(handle) = self.cluster.swarm_handle()
            && handle.is_running()
        {
            if let Err(err) = handle.shutdown() {
                warn!(error = %err, "ClusterCoordinator: shutdown signal failed");
                return;
            }
            info!("ClusterCoordinator: swarm shutdown signaled");

            if let Err(err) = handle
                .wait_for_shutdown(std::time::Duration::from_secs(10))
                .await
            {
                warn!(error = %err, "ClusterCoordinator: swarm runtime shutdown timed out");
            } else {
                info!("ClusterCoordinator: swarm runtime shutdown complete");
            }
        }
    }
}

impl Message<DiscoverPeers> for ClusterCoordinator {
    type Reply = Result<Vec<NodeInfo>>;

    async fn handle(
        &mut self,
        _msg: DiscoverPeers,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        match self.cluster.discover_peers().await {
            Ok(peers) => {
                info!(
                    peer_count = peers.len(),
                    "ClusterCoordinator: peers discovered"
                );
                Ok(peers)
            }
            Err(err) => {
                warn!(error = %err, "ClusterCoordinator: discover_peers failed");
                Err(err)
            }
        }
    }
}

impl Message<GetStatus> for ClusterCoordinator {
    type Reply = ClusterStatus;

    async fn handle(
        &mut self,
        _msg: GetStatus,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // Ensure authoritative state is synced before reporting
        self.sync_expected_nodes();

        let mut status = self.cluster.get_cluster_status();

        // Use authoritative state from coordinator for health and node counts
        let (health, _total, active) = match &self.state {
            ClusterState::Active {
                active_nodes,
                total_expected,
                ..
            } => ("green", *total_expected, *active_nodes),
            ClusterState::Degraded {
                active_nodes,
                inactive_nodes,
            } => ("yellow", active_nodes + inactive_nodes, *active_nodes),
            ClusterState::Failed { .. } => {
                let connected_peers = self
                    .cluster
                    .peer_nodes
                    .values()
                    .filter(|n| n.status == NodeStatus::Connected)
                    .count();
                let active = connected_peers + 1;
                let configured_nodes = self.cluster.cluster_config.cluster_nodes.len();
                let discovered_nodes = self.expected_nodes.len();
                let _total = configured_nodes.max(discovered_nodes);
                ("red", _total, active)
            }
        };

        status.health = health.to_string();
        let configured_nodes = self.cluster.cluster_config.cluster_nodes.len();
        let discovered_nodes = self.expected_nodes.len();
        status.total_nodes = configured_nodes.max(discovered_nodes);
        status.connected_nodes = active;

        // Calculate total_shards from shard assignments which is our authoritative global map
        status.total_shards = self.shard_assignments.len();
        status.active_shards = self
            .shard_assignments
            .values()
            .filter(|s| s.node_id == self.cluster.local_node_id)
            .count();
        status.nodes_not_ready = self.nodes_not_ready();
        if !status.nodes_not_ready.is_empty() && status.health == "green" {
            status.health = "yellow".to_string();
        }

        info!(
            cluster = %status.cluster_name,
            health = %status.health,
            total = status.total_nodes,
            connected = status.connected_nodes,
            shards = status.total_shards,
            "ClusterCoordinator: status snapshot"
        );
        status
    }
}

impl Message<RoutingUpdated> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        _msg: RoutingUpdated,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.cluster.routing_updated();
        info!("ClusterCoordinator: routing table updated");
    }
}

impl Message<DialFailed> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: DialFailed,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.cluster.dial_failed();
        warn!(
            peer = ?msg.peer_id,
            error = %msg.error,
            "ClusterCoordinator: dial failed"
        );
    }
}

impl Message<PeerUnresponsive> for ClusterCoordinator {
    type Reply = ();

    /// Counted only; the swarm has already closed the connection, and the peer is marked lost
    /// through `PeerLost` if that was its last one.
    async fn handle(
        &mut self,
        msg: PeerUnresponsive,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.cluster.ping_failed();
        warn!(
            peer = %msg.peer_id,
            error = %msg.error,
            "ClusterCoordinator: peer failed a liveness ping"
        );
    }
}

impl Message<PeerDiscovered> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: PeerDiscovered,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // A peer's name comes with its shard map, which can arrive before this does.
        let name = self
            .expected_nodes
            .get(&msg.node_id)
            .and_then(|node| node.node_name.clone());
        self.cluster
            .peer_discovered(msg.node_id, msg.address.clone(), name);
        let node_identity = self.format_node_identity(msg.node_id);
        info!(node = %node_identity, addr = %msg.address, "ClusterCoordinator: peer discovered");

        // Evaluate state (e.g., WaitingForPeers -> Active if all nodes joined)
        self.evaluate_and_transition_state();

        // Persist snapshot after peer discovery (debounced)
        self.persist_snapshot();

        // On every connection, not only once every expected node is up, which with one node
        // down never happens (OB26): the peer or this node may have changed while they were
        // apart, or the peer may be a node this one refused, started again.
        if let Some(link) = self.links.met(msg.node_id) {
            let coordinator = ctx.actor_ref().downgrade();
            for task in link.tasks(&coordinator, self.remote_peer_pool.as_ref()) {
                self.spawn_peer_task(task);
            }
        }
    }
}

impl Message<SetLocalOrchestrator> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: SetLocalOrchestrator,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        info!("ClusterCoordinator: received local orchestrator reference");
        self.local_orchestrator = Some(msg.orchestrator);
        self.local_stores = msg.stores.iter().map(Arc::downgrade).collect();
        self.system_store = Some(msg.system_store);
        // One saved with the members by a node that stopped before it could forget it.
        self.forget_lost_newcomers();
        self.evaluate_and_transition_state();
    }
}

/// Signalled when a member refused this node's shards and this node holds no documents: the
/// node shuts down as on a stop signal, and exits with [`JOIN_REFUSAL`] as its error.
pub static JOIN_REFUSED: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// Why the cluster refused this node: the first reason a member gave.
pub static JOIN_REFUSAL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[remote_message("cameo.coordinator.join_refused")]
impl Message<JoinRefused> for ClusterCoordinator {
    type Reply = ();

    /// A newcomer stops: it holds no documents, so stopping costs nothing, and serving would
    /// write into key ranges the cluster does not route to it. A node that holds documents is
    /// not a newcomer — two clusters met — so it keeps running, and refuses theirs in turn.
    async fn handle(
        &mut self,
        msg: JoinRefused,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.holds_documents() {
            error!(
                by = %msg.by,
                reason = %msg.reason,
                "ClusterCoordinator: a node refused this node's shards; this node holds documents of its own, so it keeps running"
            );
            return;
        }
        error!(by = %msg.by, reason = %msg.reason, "ClusterCoordinator: the cluster refused this node's shards; shutting down");
        if JOIN_REFUSAL.set(msg.reason).is_ok() {
            JOIN_REFUSED.notify_one();
        }
    }
}

impl Message<GetDeleteTargets> for ClusterCoordinator {
    type Reply = DeleteTargets;

    async fn handle(
        &mut self,
        _msg: GetDeleteTargets,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        DeleteTargets {
            local_orchestrator: self.local_orchestrator.clone(),
            peers: self.members(),
            pool: self.remote_peer_pool.clone(),
            system_store: self.system_store.clone(),
            links: self.links.clone(),
        }
    }
}

/// Delete an index on this node and on every peer, from the caller's task.
///
/// **Not a coordinator handler, and that is the point.** It was one, and it awaited the local
/// orchestrator's delete from inside the coordinator's mailbox — while the orchestrator's own
/// handlers ask the coordinator (for peers, for shard assignments, to register a shard). A
/// delete arriving while the orchestrator was inside one of those left each actor waiting on the
/// other, permanently: neither ask has a timeout. The coordinator now only hands over who to
/// ask ([`GetDeleteTargets`]), which it answers without waiting on anyone.
///
/// Returns an `OrchestratorError` rather than a `String`, so the outcome keeps its verdict. A
/// delete that could not reach one node leaves the index alive there and is worth retrying; a
/// delete the local node could not perform at all is not. Collapsed into one string both
/// arrived at the HTTP boundary as `500`, which reads as "this failed, and not because of you"
/// for the one case where a retry is exactly what the caller should do.
pub(crate) async fn delete_index_cluster(
    targets: DeleteTargets,
    msg: DeleteIndexCluster,
) -> Result<JsonValue, crate::node::OrchestratorError> {
    info!(
        index = %msg.index,
        delete_schema = %msg.delete_schema,
        "ClusterCoordinator: coordinating index deletion across cluster"
    );

    // 1. Delete from local node first
    let local_result = if let Some(local_orchestrator) = &targets.local_orchestrator {
        local_orchestrator
            .ask(crate::node::ClientOp::DeleteIndex {
                index: msg.index.clone(),
                delete_schema: msg.delete_schema,
            })
            .await
            // The orchestrator's own error, when it produced one, rather than a description
            // of it: it already carries the verdict the caller's status is read from.
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(err) => err,
                other => crate::node::OrchestratorError::NotReady(format!(
                    "Failed to communicate with local orchestrator: {}",
                    other
                )),
            })
    } else {
        Err(crate::node::OrchestratorError::NotReady(
            "Local orchestrator not available".to_string(),
        ))
    };

    // 2. Forward delete request to all remote nodes in parallel
    let known_peers = targets.peers;
    let pool = targets.pool;
    let links = targets.links;
    let remote_delete_futures: Vec<_> = known_peers
        .into_iter()
        .map(|peer| {
            let index = msg.index.clone();
            let delete_schema = msg.delete_schema;
            let pool = pool.clone();
            async move {
                let delete_msg = crate::node::ClientOp::DeleteIndex {
                    index: index.clone(),
                    delete_schema,
                };
                // Under the pool's deadline, lookup and ask together, the way every other
                // conversation with a peer's orchestrator runs (ROADMAP O2): a lost peer is
                // answered at once instead of dialled, and a wedged one does not hold the delete
                // past the remote timeout. `remote_answer` keeps the verdict of a peer that ran
                // the delete and refused it apart from one that never received the message.
                let answer = match &pool {
                    // It may hold the index and cannot be asked, so the delete is not confirmed.
                    _ if !peer.connected => Err(crate::node::OrchestratorError::PeerUnreachable {
                        message: "not connected".to_string(),
                    }),
                    Some(pool) => {
                        pool.converse(peer.node_id, async {
                            let remote =
                                crate::node::lookup_peer_orchestrator(pool, peer.node_id).await?;
                            crate::node::remote_answer(remote.ask(&delete_msg).await)
                        })
                        .await
                    }
                    None => Err(crate::node::OrchestratorError::PeerUnreachable {
                        message: format!(
                            "no remote peer pool on this node to reach node {}",
                            peer.node_id
                        ),
                    }),
                };
                let result = match answer {
                    Ok(result) => {
                        info!(
                            node_id = %peer.node_id,
                            address = %peer.address,
                            "Successfully deleted index from remote node"
                        );
                        Ok(result)
                    }
                    Err(e) => {
                        warn!(
                            node_id = %peer.node_id,
                            address = %peer.address,
                            error = %e,
                            "Failed to delete index from remote node"
                        );
                        Err(format!("node {}: {}", peer.node_id, e))
                    }
                };
                (peer, result)
            }
        })
        .collect();

    let mut remote_results = Vec::new();
    let (mut told, mut missed) = (Vec::new(), Vec::new());
    for (peer, result) in futures::future::join_all(remote_delete_futures).await {
        match &result {
            Ok(_) => told.push(peer.node_id),
            Err(_) => missed.push(peer.node_id),
        }
        remote_results.push(result);
    }
    // The records of a dropped index are compared again, which finishes the drop there: by this
    // node, and by those it told, which may be connected to one that it is not. A delete that keeps
    // the schema leaves no record to compare: that one is the caller's to send again.
    if msg.delete_schema && !missed.is_empty() {
        for peer in &missed {
            links.owe(*peer, Debt::Schemas);
        }
        tell_of_missed(pool.as_ref(), told, PeersMissed(missed)).await;
    }

    // Combine local and remote results
    let mut all_errors = Vec::new();

    // The local node's failure is returned as its own error, verdict intact: the caller
    // asked *this* node to delete an index and it could not, which is not a matter of
    // reaching anyone else. It is checked first for the same reason — a local fault is the
    // caller's answer even when every peer succeeded.
    if let Err(err) = local_result {
        error!(error = %err, "Index deletion failed on local node");
        // The peers may have dropped it, and their records finish it here.
        if msg.delete_schema {
            links.owe_everyone(Debt::Schemas);
        }
        return Err(err);
    }
    info!("Index deletion succeeded on local node");

    for (i, result) in remote_results.into_iter().enumerate() {
        match result {
            Ok(_) => {
                info!("Index deletion succeeded on remote node {}", i + 1);
            }
            Err(e) => {
                warn!(error = %e, "Index deletion failed on remote node {}", i + 1);
                all_errors.push(e);
            }
        }
    }

    // Return overall result
    if all_errors.is_empty() {
        return Ok(serde_json::json!({
            "status": "success",
            // "across all nodes" read as a boast on a standalone node, which has one.
            // This says the same thing and stays true whatever the node count is.
            "message": "Index deleted everywhere it was held",
            "index": msg.index,
            "delete_schema": msg.delete_schema
        }));
    }

    // Deleted here, and not confirmed on a node that did not answer. Reported as
    // unavailable rather than as a server fault because the caller's next move is to retry:
    // the delete is idempotent, the existence check ahead of it looks cluster-wide, and once
    // the node is back the retry finishes the job. A `500` would have said the opposite.
    //
    // Deliberately conservative, and it cannot be otherwise: a node that did not answer
    // cannot be asked whether it held this index, so "unreachable" and "unreachable and
    // holding it" are one case here. Announcing success while a possible holder was never
    // contacted is the worse mistake. The retry then ends in a `404` when nothing is left,
    // which is why the message says so — being told to retry and then getting a `404` reads
    // as a failure otherwise, when it is the confirmation.
    //
    // A peer that ran the delete and refused it for its own reasons is folded in here too.
    // Its verdict is not carried through: what the caller needs to know is that the index
    // may survive somewhere, and that is the same either way. The reason is preserved in the
    // message and in the warning logged above.
    Err(crate::node::OrchestratorError::PeerUnreachable {
        // The reasons go last: each one is already a sentence about a node, so any
        // phrasing that reads them as a noun ("but <reason> could not be reached")
        // comes out mangled.
        message: format!(
            "index '{}' was deleted here, but the cluster could not confirm it is gone \
                     everywhere; retry once the cluster is whole, and a 404 then means nothing \
                     is left to delete. Unconfirmed: {}",
            msg.index,
            all_errors.join("; ")
        ),
    })
}

/// Tell each of `told` which peers a drop did not reach. One that does not hear it is no worse off
/// than before: the peers missed are owed the drop by this node as well.
async fn tell_of_missed(pool: Option<&Arc<RemotePeerPool>>, told: Vec<Uuid>, missed: PeersMissed) {
    futures::future::join_all(told.into_iter().map(async |peer| {
        let missed = &missed;
        let answer = converse_with_coordinator(pool, peer, |remote| async move {
            remote.ask(missed).await.map_err(|err| err.to_string())
        })
        .await;
        if let Err(reason) = answer {
            debug!(node = %peer, reason = %reason, "Not told which peers a drop did not reach");
        }
    }))
    .await;
}

impl Message<PeerLost> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: PeerLost,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.cluster.peer_lost(msg.node_id);
        let node_identity = self.format_node_identity(msg.node_id);
        warn!(node = %node_identity, "ClusterCoordinator: peer lost");
        self.links.lost(msg.node_id);
        self.forget_lost_newcomers();

        // Invalidate cached remote actor refs for this peer
        if let Some(pool) = &self.remote_peer_pool {
            pool.invalidate_peer(msg.node_id);
        }

        // Persist snapshot after peer loss
        self.evaluate_and_transition_state();
        self.persist_snapshot();
    }
}

/// Remote message handler to merge remote shard assignments.
#[remote_message("cameo.coordinator.merge_remote_shards")]
impl Message<MergeRemoteShards> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: MergeRemoteShards,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // A refusal is told by this node's own exchange with the sender, which is confirmed.
        let _ = self.merge_remote_shards(msg);
    }
}

/// A connected peer's own map, taken from it by the exchange of [`super::link`]. Answered with
/// what to send back: this node's map, or why the peer's shards were refused.
impl Message<PeerShardMap> for ClusterCoordinator {
    type Reply = Result<MergeRemoteShards, JoinRefused>;

    async fn handle(
        &mut self,
        msg: PeerShardMap,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let taken = MergeRemoteShards {
            node_id: msg.peer,
            // Neither is part of the answer a peer gives; its own push carries them.
            node_name: String::new(),
            generation: 0,
            shard_checksum: 0,
            shards: msg.shards,
        };
        if let Some(refusal) = self.merge_remote_shards(taken) {
            return Err(refusal);
        }
        let (generation, shard_checksum) = self.get_cluster_state_info();
        Ok(MergeRemoteShards {
            node_id: self.cluster.local_node_id,
            node_name: self.cluster.local_node_name.clone(),
            shards: self.shard_assignments.clone(),
            generation,
            shard_checksum,
        })
    }
}

#[remote_message("cameo.coordinator.nodes_refused")]
impl Message<NodesRefused> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: NodesRefused,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.leave_out(msg);
    }
}

impl Message<GetRefusals> for ClusterCoordinator {
    type Reply = Option<NodesRefused>;

    async fn handle(
        &mut self,
        _msg: GetRefusals,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let local = self.cluster.local_node_id;
        let refused = self.refused_nodes.iter();
        let nodes: Vec<Uuid> = refused
            .filter(|(_, by)| **by == local)
            .map(|(node, _)| *node)
            .collect();
        if nodes.is_empty() {
            return None;
        }
        Some(NodesRefused {
            by: local,
            nodes,
            index: self.live_index()?,
        })
    }
}

impl ClusterCoordinator {
    /// Merge the shard map `msg` brings. What the sender says of its own shards wins; what it
    /// says of another node's only fills in an owner nothing is known of, so a map it has not
    /// brought up to date cannot undo what that owner said itself.
    ///
    /// Answers the refusal to send when the sender's shards are not taken in (V1).
    pub(crate) fn merge_remote_shards(&mut self, msg: MergeRemoteShards) -> Option<JoinRefused> {
        let MergeRemoteShards {
            node_id: sender,
            node_name,
            mut shards,
            generation: remote_generation,
            shard_checksum: remote_checksum,
        } = msg;

        if let Some(refusal) = self.refuse_unknown_owners(sender, &mut shards) {
            return Some(refusal);
        }
        self.mapped_nodes.insert(sender);
        let owned = shards.values().filter(|meta| meta.node_id == sender);
        self.note_sender(sender, node_name, owned.count());

        // Identical data needs no merge, only the higher generation.
        let (local_generation, local_checksum) = self.get_cluster_state_info();
        if local_checksum == remote_checksum {
            self.sync_generation_if_needed(remote_generation, remote_checksum);
            debug!(
                remote_node = %sender,
                remote_generation,
                remote_checksum,
                local_generation,
                local_checksum,
                "ClusterCoordinator: skipping merge - data identical, synced generations"
            );
            self.tell_changed_gap();
            return None;
        }

        // No "seen this state from this node before" skip. It keyed on the (generation,
        // checksum) a push carried, and three handlers wrote that key with three meanings: a
        // peer's DHT metadata, a state query, and a merge. A push whose pair matched the peer's
        // DHT metadata was dropped as a repeat before its shards were ever merged, and every pull
        // carries the placeholder pair (0, 0), so only a node's first pull from a peer merged —
        // a ring that missed a peer in the formation burst stayed partial for good (OB20). The
        // merge is idempotent and what it costs is decided below by what actually changed.
        self.keep_only_news(sender, &mut shards);
        self.log_against_snapshot(sender, &shards);

        // The sender's shards it no longer names are gone.
        let before = self.shard_assignments.len();
        self.shard_assignments
            .retain(|shard_id, meta| meta.node_id != sender || shards.contains_key(shard_id));
        let removed = before - self.shard_assignments.len();

        // Only a change to where shards live moves the generation, the ring and the snapshot.
        // Document counts and sizes differ between any two nodes under writes, so a merge that
        // bumped the generation for them would do so on nearly every exchange.
        let mut merged = 0;
        for (shard_id, meta) in shards {
            let routing_changed = self.shard_assignments.get(&shard_id).is_none_or(|known| {
                known.node_id != meta.node_id || known.vnode_tokens != meta.vnode_tokens
            });
            merged += usize::from(routing_changed);
            // Confirmed by its owner, so no longer only what the snapshot says.
            if meta.node_id == sender {
                self.expected_shards.remove(&shard_id);
            }
            self.shard_assignments.insert(shard_id, meta);
        }

        if merged > 0 || removed > 0 {
            self.generation += 1;
            self.rebuild_ring();
            info!(
                node = %sender,
                merged_shards = merged,
                removed_shards = removed,
                total_shards = self.shard_assignments.len(),
                remaining_expected = self.expected_shards.len(),
                "ClusterCoordinator: merged remote shard assignments, ring rebuilt"
            );
            self.evaluate_and_transition_state();
            self.persist_snapshot();
        }
        self.tell_changed_gap();
        None
    }

    /// Record what a peer says of itself: its name, and how many shards it holds. Not whether it
    /// is connected, which only its connection says: a map still on its way when the connection
    /// closed used to bring the peer back as connected, with nothing to end it.
    fn note_sender(&mut self, sender: Uuid, name: String, shard_count: usize) {
        let expected = self
            .expected_nodes
            .entry(sender)
            .or_insert_with(|| NodeInfo {
                node_id: sender,
                node_name: None,
                address: String::new(),
                status: NodeStatus::Disconnected,
                shard_count: 0,
            });
        for node in [Some(expected), self.cluster.peer_nodes.get_mut(&sender)]
            .into_iter()
            .flatten()
        {
            node.shard_count = shard_count;
            if !name.is_empty() {
                node.node_name = Some(name.clone());
            }
        }
    }

    /// Drop from a map `sender` sent what it does not decide: another node's shards when that
    /// node has said itself which it holds, or this node knows of any it holds; and a shard this
    /// node holds.
    fn keep_only_news(&self, sender: Uuid, shards: &mut HashMap<Uuid, ShardMetadata>) {
        let local = self.cluster.local_node_id;
        let known_owners: std::collections::HashSet<Uuid> = self
            .shard_assignments
            .values()
            .map(|meta| meta.node_id)
            .chain(self.mapped_nodes.iter().copied())
            .chain([local])
            .collect();
        shards.retain(|shard_id, meta| {
            let held_as = self.shard_assignments.get(shard_id).map(|m| m.node_id);
            if meta.node_id != sender {
                return held_as.is_none() && !known_owners.contains(&meta.node_id);
            }
            if held_as == Some(local) {
                warn!(node = %sender, shard = %shard_id, "ClusterCoordinator: a peer claims a shard this node holds; it stays this node's");
                return false;
            }
            true
        });
    }

    /// Log what `sender` reports of its shards against what the snapshot said of them.
    fn log_against_snapshot(&self, sender: Uuid, shards: &HashMap<Uuid, ShardMetadata>) {
        let reported: HashMap<Uuid, &ShardMetadata> = shards
            .iter()
            .filter(|(_, meta)| meta.node_id == sender)
            .map(|(id, meta)| (*id, meta))
            .collect();
        let expected: HashMap<Uuid, &ShardMetadata> = self
            .expected_shards
            .iter()
            .filter(|(_, meta)| meta.node_id == sender)
            .map(|(id, meta)| (*id, meta))
            .collect();

        let mut added = Vec::new();
        let mut matched = 0;
        let mut changed = Vec::new();
        for (shard_id, actual) in &reported {
            match expected.get(shard_id) {
                Some(known)
                    if actual.document_count != known.document_count
                        || actual.storage_bytes != known.storage_bytes =>
                {
                    changed.push((*shard_id, *known, *actual));
                }
                Some(_) => matched += 1,
                None => added.push(*shard_id),
            }
        }
        let missing: Vec<Uuid> = expected
            .keys()
            .filter(|shard_id| !reported.contains_key(shard_id))
            .copied()
            .collect();

        if matched > 0 || !added.is_empty() || !changed.is_empty() || !missing.is_empty() {
            info!(
                node = %sender,
                matched,
                added = added.len(),
                changed = changed.len(),
                missing = missing.len(),
                "ClusterCoordinator: reconciling node state with snapshot"
            );
        }
        if !added.is_empty() {
            info!(node = %sender, shards = ?added, "New shards not in snapshot");
        }
        for (shard_id, expected, actual) in &changed {
            info!(
                node = %sender,
                shard = %shard_id,
                expected_docs = expected.document_count,
                actual_docs = actual.document_count,
                expected_bytes = expected.storage_bytes,
                actual_bytes = actual.storage_bytes,
                "Shard state changed since snapshot"
            );
        }
        if !missing.is_empty() {
            warn!(
                node = %sender,
                shards = ?missing,
                "Expected shards from snapshot not reported by node"
            );
        }
    }
}

/// Whether the caller, a node of 0.3, should push its map: those ask before they do. A node of
/// this version pushes its map on every exchange and does not ask.
#[remote_message("cameo.coordinator.query_cluster_state")]
impl Message<QueryClusterState> for ClusterCoordinator {
    type Reply = Result<ClusterStateResponse, String>;

    async fn handle(
        &mut self,
        msg: QueryClusterState,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (local_generation, local_checksum) = self.get_cluster_state_info();

        // Check if data is identical - if so, sync generations
        if local_checksum == msg.shard_checksum {
            self.sync_generation_if_needed(msg.generation, msg.shard_checksum);
        }

        // The caller needs our map when it holds different data. This used to record the
        // caller's state first and then ask whether that state had been seen before — which it
        // always just had, so the answer was always "no" and the exchange never pushed (OB20).
        let needs_full_sync = local_checksum != msg.shard_checksum;

        debug!(
            remote_node = %msg.node_id,
            remote_generation = msg.generation,
            remote_checksum = msg.shard_checksum,
            local_generation,
            local_checksum,
            needs_full_sync,
            "ClusterCoordinator: received cluster state query"
        );

        Ok(ClusterStateResponse {
            node_id: self.cluster.local_node_id,
            generation: local_generation,
            shard_checksum: local_checksum,
            needs_full_sync,
        })
    }
}

impl Message<RouteOperation> for ClusterCoordinator {
    type Reply = RoutingDecision;

    async fn handle(
        &mut self,
        msg: RouteOperation,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.decide_route(msg.routing_key, msg.operation_type)
    }
}

/// Bound on one conversation with a peer's coordinator — the lookup and the ask together — so
/// a dead peer costs a task a few seconds, not forever: kameo remote asks carry no reply
/// timeout of their own.
const SHARD_MAP_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// One conversation with a peer's coordinator — finding it, then whatever `ask` does with it —
/// under [`SHARD_MAP_FETCH_TIMEOUT`] as a whole.
///
/// Kameo's remote asks carry no deadline of their own, so a wedged peer would hold the task that
/// asked it until shutdown (ROADMAP O2). A peer the pool knows is lost is not asked. `Ok(None)`
/// is a peer whose coordinator is not registered yet.
pub(super) async fn converse_with_coordinator<T, Fut>(
    pool: Option<&Arc<RemotePeerPool>>,
    peer: Uuid,
    ask: impl FnOnce(RemoteActorRef<ClusterCoordinator>) -> Fut,
) -> Result<Option<T>, String>
where
    Fut: std::future::Future<Output = Result<T, String>>,
{
    if pool.is_some_and(|pool| pool.is_lost(peer)) {
        return Err(format!("node {peer} is not reachable"));
    }
    let conversation = async {
        let found = match pool {
            Some(pool) => pool
                .get_coordinator(peer)
                .await
                .map_err(|e| e.to_string())?,
            None => RemoteActorRef::<ClusterCoordinator>::lookup(format!("coordinator-{peer}"))
                .await
                .map_err(|e| e.to_string())?,
        };
        match found {
            Some(coordinator) => ask(coordinator).await.map(Some),
            None => Ok(None),
        }
    };
    match tokio::time::timeout(SHARD_MAP_FETCH_TIMEOUT, conversation).await {
        Ok(answer) => answer,
        Err(_) => {
            // A cached ref to a peer that stopped answering is the likeliest reason; drop it so
            // the next conversation looks the peer up afresh.
            if let Some(pool) = pool {
                pool.invalidate_peer(peer);
            }
            Err(format!(
                "node {peer} did not answer within {}s",
                SHARD_MAP_FETCH_TIMEOUT.as_secs()
            ))
        }
    }
}

impl Message<NewsHere> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: NewsHere,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.links.owe_everyone(msg.0);
    }
}

#[remote_message("cameo.coordinator.peers_missed")]
impl Message<PeersMissed> for ClusterCoordinator {
    type Reply = ();

    async fn handle(
        &mut self,
        msg: PeersMissed,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        for peer in msg.0 {
            self.links.owe(peer, Debt::Schemas);
        }
    }
}

/// A cluster snapshot waiting for the writer: what `persist_snapshot` read of the coordinator.
pub(crate) struct PendingSnapshot {
    config: PersistedClusterConfig,
    shards: HashMap<Uuid, ShardMetadata>,
    nodes: HashMap<Uuid, NodeInfo>,
    ring: ConsistentRing,
}

/// The snapshot writer: one write at a time, always of the latest snapshot queued. Ends when
/// the coordinator is gone, after writing one it queued last.
async fn write_snapshots(
    store: Arc<ClusterStateStore>,
    mut pending: tokio::sync::watch::Receiver<Option<Arc<PendingSnapshot>>>,
) {
    while pending.changed().await.is_ok() {
        let Some(snapshot) = pending.borrow_and_update().clone() else {
            continue;
        };
        let store = Arc::clone(&store);
        let written = task::spawn_blocking(move || {
            store
                .persist_cluster_snapshot(
                    &snapshot.config,
                    &snapshot.shards,
                    &snapshot.nodes,
                    &snapshot.ring,
                )
                .map(|()| snapshot)
        })
        .await;
        match written {
            Ok(Ok(snapshot)) => info!(
                generation = snapshot.config.generation,
                shards = snapshot.shards.len(),
                nodes = snapshot.nodes.len(),
                "Cluster snapshot persisted"
            ),
            Ok(Err(e)) => error!(error = %e, "Failed to persist cluster snapshot"),
            Err(e) => error!(error = %e, "Cluster snapshot write did not finish"),
        }
    }
}

impl Message<RequestBootstrapRedial> for ClusterCoordinator {
    type Reply = Result<()>;

    async fn handle(
        &mut self,
        msg: RequestBootstrapRedial,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // The swarm decides: it redials only when the node has no peer at all, so a caller
        // that hits a routing failure on a connected node costs one channel send.
        debug!(reason = %msg.reason, "RequestBootstrapRedial: asking the swarm to check its seeds");
        if let Some(handle) = self.cluster.swarm_handle()
            && let Err(e) = handle.request_seed_redial()
        {
            warn!(reason = %msg.reason, error = %e, "RequestBootstrapRedial: swarm unavailable");
        }
        Ok(())
    }
}

impl Message<GetKnownPeers> for ClusterCoordinator {
    type Reply = Vec<KnownPeer>;

    async fn handle(
        &mut self,
        _msg: GetKnownPeers,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.known_peers(self.cluster.peer_nodes.values())
    }
}

impl Message<GetBroadcastPeers> for ClusterCoordinator {
    type Reply = Vec<KnownPeer>;

    /// Every other member, so that one not connected is counted as a node that did not answer.
    async fn handle(
        &mut self,
        _msg: GetBroadcastPeers,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.members()
    }
}

// ============================================================================
// Cleanup on Drop
// ============================================================================

impl Drop for ClusterCoordinator {
    fn drop(&mut self) {
        self.peer_tasks.cancel();
        if let Some(handle) = self.cluster.swarm_handle()
            && handle.is_running()
            && let Err(error) = handle.shutdown()
        {
            warn!(%error, "ClusterCoordinator drop: failed to signal swarm shutdown");
        }
    }
}
