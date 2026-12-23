//! An edited MCP text or answer shape on every node (Z3, Z4): sent to the peers when it is made,
//! and taken from them by a node that was away. What an edit is and which of two stands is
//! [`crate::system_store`]'s; this reaches the nodes.

use std::sync::Arc;

use tracing::{debug, warn};

use super::DeleteTargets;
use super::schema_change::{Node, Reach, decode};
use crate::node::ClientOp;
use crate::system_store::{Edit, Kind, SystemStore};

/// A peer an edit did not reach.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct MissedNode {
    pub(crate) node: String,
    pub(crate) reason: String,
}

/// Send `edit`, already applied here, to every peer at once. Answers how many nodes hold it,
/// this one included, and which do not: those take it when they next connect. `peers` is what
/// [`super::GetBroadcastPeers`] answers, which counts a node expected and not met yet.
pub(crate) async fn send_edit(
    targets: DeleteTargets,
    peers: Vec<super::KnownPeer>,
    kind: Kind,
    edit: Edit,
) -> (usize, Vec<MissedNode>) {
    let named = |peer: &super::KnownPeer| match &peer.node_name {
        Some(name) => format!("{name} ({})", peer.node_id),
        None => peer.node_id.to_string(),
    };
    let (connected, away): (Vec<_>, Vec<_>) = peers.iter().partition(|peer| peer.connected);
    let mut missed: Vec<MissedNode> = away
        .into_iter()
        .map(|peer| MissedNode {
            node: named(peer),
            reason: "not connected".to_string(),
        })
        .collect();
    let reach = Reach {
        nodes: connected
            .iter()
            .map(|peer| Node::Peer(peer.node_id))
            .collect(),
        pool: targets.pool.clone(),
    };
    let op = ClientOp::ApplyEdits {
        kind,
        edits: vec![edit],
    };
    let mut applied = 1;
    // One answer per node, in the order asked.
    for (peer, (_, answer)) in connected.iter().zip(reach.ask_all(&op).await) {
        match answer {
            Ok(_) => applied += 1,
            Err(err) => {
                warn!(node = %peer.node_id, error = %err, kind = kind.what(), "an edit did not reach a node");
                missed.push(MissedNode {
                    node: named(peer),
                    reason: reason(&err.to_string()),
                });
            }
        }
    }
    (applied, missed)
}

/// `err` as the caller reads it. A build from before these edits answers that it knows no such
/// operation, listing the ones it does; what that means is that it has to be upgraded.
fn reason(err: &str) -> String {
    if err.contains("unknown variant") {
        "it runs a version that takes no such edit; it has it once it is upgraded".to_string()
    } else {
        err.to_string()
    }
}

/// Take from every connected peer the edits this node lacks. Each node pulls for itself, so both
/// ends of a connection end with the same ones. Run where the schema records are compared: when
/// a peer connects, and on that sweep's timer for a peer that was not ready then.
pub(crate) async fn sweep_edits(coordinator: &kameo::actor::ActorRef<super::ClusterCoordinator>) {
    let Ok(targets) = coordinator.ask(super::GetDeleteTargets).await else {
        return;
    };
    let Some(store) = targets.system_store.clone() else {
        return;
    };
    let reach = Reach {
        nodes: targets
            .peers
            .iter()
            .filter(|peer| peer.connected)
            .map(|peer| Node::Peer(peer.node_id))
            .collect(),
        pool: targets.pool.clone(),
    };
    for kind in Kind::ALL {
        sweep_kind(&reach, &store, kind).await;
    }
}

async fn sweep_kind(reach: &Reach, store: &Arc<SystemStore>, kind: Kind) {
    let op = ClientOp::EditsNewerThan {
        kind,
        held: store.stamps(kind),
    };
    let mut newer = Vec::new();
    for (node, answer) in reach.ask_all(&op).await {
        match answer.and_then(|value| decode::<Vec<Edit>>(&node, value)) {
            Ok(edits) => newer.extend(edits),
            // Not ready yet, or on a build before these edits were: left to the next sweep.
            Err(err) => {
                debug!(node = %node.name(), error = %err, kind = kind.what(), "no edits from a peer")
            }
        }
    }
    if newer.is_empty() {
        return;
    }
    // The same one from two peers settles in the merge only one at a time.
    newer.sort_by_key(|edit| (edit.revision, edit.node));
    let store = Arc::clone(store);
    let merged = tokio::task::spawn_blocking(move || {
        newer
            .into_iter()
            .map(|edit| store.merge(kind, vec![edit]))
            .sum::<anyhow::Result<usize>>()
    })
    .await;
    match merged {
        Ok(Ok(taken)) => tracing::info!(taken, kind = kind.what(), "edits taken from the peers"),
        Ok(Err(err)) => {
            warn!(error = %format!("{err:#}"), kind = kind.what(), "could not keep the peers' edits")
        }
        Err(err) => warn!(error = %err, kind = kind.what(), "could not keep the peers' edits"),
    }
}
