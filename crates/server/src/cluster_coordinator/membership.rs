//! Who belongs to the cluster: which node's shards are taken into the ring, and which node is
//! refused (V1), left out on a member's word (AA23), or no longer waited for (AA22); and the ID
//! by which the members know their cluster from another one (AA24).
//!
//! Two clusters with the same name and key meet as peers. Each keeps its own members, goes on, and
//! leaves the other's nodes out. A newcomer, which belongs to none, stops when it is refused. What
//! tells the two apart is the cluster ID: the node that creates the cluster's first index makes it,
//! and the members that hold an index tell it, with their shard map, to the nodes they take in. A
//! node that was refused is told none.
//!
//! A member that was away judges by what it held when it left, and its first refusal can rest on an
//! index dropped since. A member that has the drop on record goes by that, and a newcomer asks for
//! one before it stops (AA26).

use std::collections::HashMap;
use std::sync::Arc;

use kameo::message::{Context, Message};
use kameo::remote_message;
use storage::SchemaVersion;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use super::link::Debt;
use super::*;
use crate::cluster_state::ClusterId;

/// Why this node leaves a node's shards out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// It brings shards this node has never known, while this node holds an index (V1).
    Unknown,
    /// A member that holds an index refused it, and said so ([`NodesRefused`], AA23).
    Member(Uuid),
    /// It refused this node, and said that it is of this other cluster (AA24).
    OtherCluster(Uuid),
}

/// As health says it.
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => f.write_str(
                "it holds shards this node has never known, while this node holds an index",
            ),
            Self::Member(by) => write!(
                f,
                "it holds shards that node {by} refused, which holds an index"
            ),
            Self::OtherCluster(id) => write!(
                f,
                "it belongs to another cluster, {id}, with this one's key"
            ),
        }
    }
}

impl ClusterCoordinator {
    /// At the start: a node that holds an index, and has nothing saved of an ID, is a member of a
    /// cluster from before there were IDs, and makes one. The members of such a cluster can each
    /// make their own; they end with one of them ([`Self::take_cluster_id`]).
    ///
    /// One whose snapshot says it had none stays without: a newcomer that was refused can hold an
    /// index too, learned from the members in its first moments.
    pub(super) fn settle_cluster_id(&mut self) {
        if self.cluster_id != ClusterId::NotSaved {
            return;
        }
        self.cluster_id = ClusterId::None;
        if self.live_index().is_some() {
            self.make_cluster_id();
        }
    }

    fn make_cluster_id(&mut self) {
        let id = Uuid::new_v4();
        info!(cluster_id = %id, "ClusterCoordinator: this node made the cluster's ID");
        self.set_cluster_id(id);
    }

    fn set_cluster_id(&mut self, id: Uuid) {
        self.cluster_id = ClusterId::Is(id);
        self.told_cluster_id.clear();
        self.generation += 1;
        self.persist_snapshot();
    }

    /// The ID to send `peer` with this node's shard map; see [`MergeRemoteShards::cluster_id`].
    pub(super) fn cluster_id_for(&mut self, peer: Uuid) -> Option<Uuid> {
        let id = self.cluster_id.known()?;
        self.live_index()?;
        self.told_cluster_id.insert(peer);
        Some(id)
    }

    /// Take the ID that `member`, which this node took in, told with its shard map.
    ///
    /// Two members that hold an index can have different ones, each made by itself: at the first
    /// start of a version with IDs, or with a first index on each at the same time. The smaller
    /// stays, and the one that has it says so. A member that holds none takes what it is told, as
    /// its own can only be older.
    pub(super) fn take_cluster_id(&mut self, member: Uuid, told: Uuid) {
        let own = self.cluster_id.known();
        if own == Some(told) {
            return;
        }
        let holds_index = self.live_index().is_some();
        if !holds_index || own.is_none_or(|own| told < own) {
            info!(node = %member, cluster_id = %told, before = ?own, "ClusterCoordinator: a member told this node the cluster's ID");
            self.set_cluster_id(told);
        }
        if holds_index {
            self.links.owe_everyone(Debt::ShardMap);
        }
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
            self.refused_nodes.insert(node, Refusal::Unknown);
        }
        self.links.owe_everyone(Debt::Refusals);
    }

    /// Leave out the nodes a member refused, and drop what this node took of them (AA23).
    ///
    /// Only where this node holds no index, and so had no ground to refuse them itself: one that
    /// holds an index goes by its own map, in which a node that the sender does not know may be a
    /// member with documents.
    pub(crate) fn leave_out(&mut self, refused: NodesRefused) {
        let NodesRefused { by, nodes, on } = refused;
        if !self.shard_assignments.values().any(|m| m.node_id == by) {
            warn!(%by, "ClusterCoordinator: a node that is no member named nodes to leave out; ignored");
            return;
        }
        if self.live_index().is_some() {
            debug!(%by, ?nodes, "ClusterCoordinator: a member refused nodes; this one holds an index and goes by its own map");
            return;
        }
        if self.has_drop_of(&on) {
            // It takes them in once it has compared its records with this node's.
            info!(%by, ?nodes, index = on.index, "ClusterCoordinator: a member refused nodes on an index that this one knows was dropped; not left out");
            return;
        }
        for node in nodes {
            if node == self.cluster.local_node_id || self.refused_nodes.contains_key(&node) {
                continue;
            }
            info!(%node, %by, index = on.index, "ClusterCoordinator: leaving out a node that a member refused (V1)");
            self.drop_node(node, Refusal::Member(by));
            // The one that refused it may not be connected to it.
            if self.is_connected(&node) {
                self.pass_on(node, self.refusal_by(by, node, &on));
            }
        }
    }

    /// Leave `node` out, and drop what this node took of it.
    fn drop_node(&mut self, node: Uuid, refusal: Refusal) {
        self.refused_nodes.insert(node, refusal);
        let before = self.shard_assignments.len();
        self.shard_assignments
            .retain(|_, meta| meta.node_id != node);
        self.expected_shards.retain(|_, meta| meta.node_id != node);
        self.mapped_nodes.remove(&node);
        self.links.set_refused(node, true);
        let shards = before - self.shard_assignments.len();
        if self.expected_nodes.remove(&node).is_some() || shards > 0 {
            info!(%node, shards, "ClusterCoordinator: dropped the shards of a node that is left out");
            self.generation += 1;
            self.rebuild_ring();
            self.evaluate_and_transition_state();
            self.persist_snapshot();
        }
    }

    /// `node` is gone, and what it said of its cluster went with it: it is still no member, and
    /// its map decides when it is met again, unless it says the same once more.
    pub(super) fn forget_other_cluster(&mut self, node: Uuid) {
        if let Some(refusal @ Refusal::OtherCluster(_)) = self.refused_nodes.get_mut(&node) {
            *refusal = Refusal::Unknown;
        }
    }

    /// What `node` is told when `refuser`, which holds the index `on`, did not take its shards in.
    fn refusal_by(&self, refuser: Uuid, node: Uuid, on: &HeldIndex) -> JoinRefused {
        let index = &on.index;
        let cluster_id = self.cluster_id.known();
        let cluster = cluster_id.map_or_else(String::new, |id| format!(" {id}"));
        JoinRefused {
            by: self.cluster.local_node_id,
            reason: format!(
                "node {refuser} did not take the shards of node {node} into its ring: the \
                 cluster{cluster} holds index '{index}', and a node that brings shards the cluster \
                 has never known would take key ranges from it while no document moves, so a later \
                 write of an existing id would leave the old copy behind. Start the node on the \
                 data directory it had in this cluster, or start a new cluster for it."
            ),
            cluster_id,
            on: Some(on.clone()),
        }
    }

    /// What `node` of the cluster `theirs` is told when it gives its shard map all the same.
    fn refusal_across(&self, node: Uuid, theirs: Uuid) -> JoinRefused {
        let cluster_id = self.cluster_id.known();
        let ours = cluster_id.map_or_else(String::new, |id| format!(" {id}"));
        JoinRefused {
            by: self.cluster.local_node_id,
            reason: format!(
                "node {node} belongs to cluster {theirs}, and this node to cluster{ours}: they \
                 have the same key, and stay apart. Give one of them another key."
            ),
            cluster_id,
            on: None,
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

    /// The first live index this node holds a schema for. A schema rather than a document,
    /// because a declared index has its schema on every member and its documents on some. One made
    /// by a write is on the members its documents went to, so the answer can differ from node to
    /// node: a member that refuses a node on it tells the others (AA23).
    fn live_index(&self) -> Option<HeldIndex> {
        live_index_of(&self.local_stores.first()?.upgrade()?)
    }

    /// Whether this node has it on record that the index `on` was dropped, and not only an older
    /// one of its name.
    fn has_drop_of(&self, on: &HeldIndex) -> bool {
        let store = self.local_stores.first().and_then(std::sync::Weak::upgrade);
        let records = store.and_then(|store| store.schema_records().ok());
        records.into_iter().flatten().any(|record| {
            record.dropped && record.index == on.index && on.dropped_by(record.version)
        })
    }

    /// Whether this node belongs to no cluster yet, and so stops when one refuses it.
    pub(crate) fn is_newcomer(&self) -> bool {
        self.cluster_id.known().is_none() && !self.holds_documents()
    }

    /// Stop, as a newcomer that a member refused, unless another member of that cluster has the
    /// drop of the index it was refused on: the refuser was away for it, and takes this node in
    /// once it has heard of it (AA26).
    ///
    /// Asked in a task, as a member asked here can be asking this node something at that moment.
    fn stop_unless_outdated(&self, refusal: JoinRefused) {
        let question = refusal.on.clone().zip(refusal.cluster_id);
        let question = question.map(|(on, cluster_id)| WasDropped { on, cluster_id });
        let peers = self.cluster.peer_nodes.keys().copied();
        let others: Vec<Uuid> = peers
            .filter(|peer| *peer != refusal.by && self.is_connected(peer))
            .collect();
        let pool = self.remote_peer_pool.clone();
        self.spawn_peer_task(async move {
            if let Some(question) = &question {
                let answers = futures::future::join_all(others.into_iter().map(|member| {
                    converse_with_coordinator(pool.as_ref(), member, |remote| async move {
                        remote.ask(question).await.map_err(|err| err.to_string())
                    })
                }));
                if answers.await.contains(&Ok(Some(true))) {
                    warn!(by = %refusal.by, index = question.on.index, "ClusterCoordinator: a member refused this node's shards on an index that another knows was dropped; this node stays, and is taken in once that member has heard of it");
                    return;
                }
            }
            error!(by = %refusal.by, reason = %refusal.reason, "ClusterCoordinator: the cluster refused this node's shards; shutting down");
            if JOIN_REFUSAL.set(refusal.reason).is_ok() {
                JOIN_REFUSED.notify_one();
            }
        });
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
        if let Some(Refusal::OtherCluster(theirs)) = self.refused_nodes.get(&sender) {
            return Some(self.refusal_across(sender, *theirs));
        }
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
        let on = if unknown.is_empty() {
            None
        } else {
            self.live_index()
        };
        let Some(on) = on else {
            let stays_out = |node: &Uuid| match self.refused_nodes.get(node) {
                Some(Refusal::OtherCluster(_)) => true,
                Some(Refusal::Member(by)) => ![*node, *by].contains(&sender),
                Some(Refusal::Unknown) | None => false,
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
        let mut counted = false;
        for owner in &unknown {
            counted |= self.expected_nodes.remove(owner).is_some();
            if self
                .refused_nodes
                .insert(*owner, Refusal::Unknown)
                .is_none()
            {
                error!(node = %owner, index = on.index, "ClusterCoordinator: refused a node that brings new shards (V1)");
            } else {
                debug!(node = %owner, "ClusterCoordinator: shards of a refused node left out again");
            }
        }
        // Counted as a member from its connection on, until its map was here to judge.
        if counted {
            self.evaluate_and_transition_state();
        }
        unknown
            .contains(&sender)
            .then(|| self.refusal_by(local, sender, &on))
    }
}

/// The first live index a shard's store holds a schema for.
pub(crate) fn live_index_of(store: &Arc<storage::HybridStore>) -> Option<HeldIndex> {
    let records = store.schema_records().ok()?;
    records
        .into_iter()
        .find(|record| !record.dropped)
        .map(|record| HeldIndex {
            index: record.index,
            version: record.version,
        })
}

/// Signalled when a member refused this node's shards and this node holds no documents: the
/// node shuts down as on a stop signal, and exits with [`JOIN_REFUSAL`] as its error.
pub static JOIN_REFUSED: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// Why the cluster refused this node: the first reason a member gave.
pub static JOIN_REFUSAL: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[remote_message("cameo.coordinator.join_refused")]
impl Message<JoinRefused> for ClusterCoordinator {
    type Reply = ();

    /// A newcomer stops, unless the refusal is out of date: it holds no documents, so stopping
    /// costs nothing, and serving would write into key ranges the cluster does not route to it. A
    /// node that has a cluster's ID or holds documents is no newcomer — two clusters met — so it
    /// keeps running. It refuses theirs in turn when it holds an index. A member that holds none
    /// has no such ground, and goes by what the other node says of its cluster.
    async fn handle(
        &mut self,
        msg: JoinRefused,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if !self.is_newcomer() {
            let own = self.cluster_id.known();
            error!(
                by = %msg.by,
                reason = %msg.reason,
                cluster_id = ?own,
                "ClusterCoordinator: a node refused this node's shards; this node belongs to a cluster or holds documents of its own, so it keeps running"
            );
            if let (Some(own), Some(theirs)) = (own, msg.cluster_id)
                && own != theirs
                && self.live_index().is_none()
            {
                self.drop_node(msg.by, Refusal::OtherCluster(theirs));
            }
            return;
        }
        self.stop_unless_outdated(msg);
    }
}

#[remote_message("cameo.coordinator.was_dropped")]
impl Message<WasDropped> for ClusterCoordinator {
    type Reply = bool;

    /// Yes only within one cluster: another one's index of the same name is another index.
    async fn handle(
        &mut self,
        msg: WasDropped,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.cluster_id.known() == Some(msg.cluster_id) && self.has_drop_of(&msg.on)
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
        let refused = self.refused_nodes.iter();
        let nodes: Vec<Uuid> = refused
            .filter(|(_, refusal)| **refusal == Refusal::Unknown)
            .map(|(node, _)| *node)
            .collect();
        if nodes.is_empty() {
            return None;
        }
        Some(NodesRefused {
            by: self.cluster.local_node_id,
            nodes,
            on: self.live_index()?,
        })
    }
}

impl Message<IndexCreated> for ClusterCoordinator {
    type Reply = ();

    /// The cluster's first index makes its ID. Any index is a reason to tell it to a peer that was
    /// not told, as one that joined while the cluster held none.
    async fn handle(
        &mut self,
        _msg: IndexCreated,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        if self.cluster_id.known().is_none() {
            self.make_cluster_id();
        }
        for peer in self.cluster.peer_nodes.keys() {
            if !self.told_cluster_id.contains(peer) {
                self.links.owe(*peer, Debt::ShardMap);
            }
        }
    }
}
