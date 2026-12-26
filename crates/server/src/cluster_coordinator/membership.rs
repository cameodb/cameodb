//! Who belongs to the cluster: which node's shards are taken into the ring, and which node is
//! refused (V1), left out on a member's word (AA23), or no longer waited for (AA22).

use std::collections::HashMap;
use std::sync::Arc;

use kameo::message::{Context, Message};
use kameo::remote_message;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use super::link::Debt;
use super::*;

impl ClusterCoordinator {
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
}

/// The first live index a shard's store holds a schema for.
pub(crate) fn live_index_of(store: &Arc<storage::HybridStore>) -> Option<String> {
    let records = store.schema_records().ok()?;
    records
        .into_iter()
        .find(|record| !record.dropped)
        .map(|record| record.index)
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
