//! An edited MCP text or answer shape on every node (Z3, Z4): sent to the peers when it is made,
//! and exchanged with a peer that connects or was not reached. A node to which an edit is news
//! compares its own with every peer in turn, so it also reaches one that the node it was made on
//! does not. What an edit is and which of two stands is [`crate::system_store`]'s; this reaches
//! the nodes.

use std::sync::Arc;

use tracing::warn;
use uuid::Uuid;

use super::DeleteTargets;
use super::link::Debt;
use super::schema_change::{Node, Reach, decode, unknown_there};
use crate::node::{ClientOp, OrchestratorError};
use crate::system_store::{Compared, Edit, Kind, SystemStore};

/// A peer an edit did not reach.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct MissedNode {
    pub(crate) node: String,
    pub(crate) reason: String,
}

/// Send `edit`, already applied here, to every peer at once. Answers how many nodes hold it,
/// this one included, and which do not: one that is connected is sent it again until it takes it,
/// one that is not takes it when it connects. `peers` is what [`super::GetBroadcastPeers`]
/// answers, which counts a node expected and not met yet.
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
        links: targets.links.clone(),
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
                targets.links.owe(peer.node_id, Debt::Edits);
                missed.push(MissedNode {
                    node: named(peer),
                    reason: reason(&err),
                });
            }
        }
    }
    (applied, missed)
}

/// `err` as the caller reads it. A build from before these edits answers that it knows no such
/// operation, listing the ones it does; what that means is that it has to be upgraded.
fn reason(err: &OrchestratorError) -> String {
    if unknown_there(err) {
        "it runs a version that takes no such edit; it has it once it is upgraded".to_string()
    } else {
        err.to_string()
    }
}

/// Take from `peer` the edits this node lacks and give it those that it lacks, so that both end
/// with the same ones.
pub(super) async fn exchange_edits(
    coordinator: &kameo::actor::ActorRef<super::ClusterCoordinator>,
    peer: Uuid,
) -> Result<(), String> {
    let targets = coordinator
        .ask(super::GetDeleteTargets)
        .await
        .map_err(|err| err.to_string())?;
    let Some(store) = targets.system_store else {
        return Ok(());
    };
    let there = Node::Peer(peer);
    let reach = Reach {
        nodes: Vec::new(),
        pool: targets.pool,
        links: targets.links,
    };
    for kind in Kind::ALL {
        exchange_kind(&reach, &there, &store, kind).await?;
    }
    Ok(())
}

async fn exchange_kind(
    reach: &Reach,
    there: &Node,
    store: &Arc<SystemStore>,
    kind: Kind,
) -> Result<(), String> {
    let compare = ClientOp::CompareEdits {
        kind,
        held: store.stamps(kind),
    };
    let theirs = match reach.ask(there, compare).await {
        Ok(value) => decode::<Compared>(there, value).map_err(|err| err.to_string())?,
        // On a build before these edits were.
        Err(err) if unknown_there(&err) => return Ok(()),
        Err(err) => return Err(err.to_string()),
    };
    if !theirs.newer.is_empty() {
        let store = Arc::clone(store);
        let taken = tokio::task::spawn_blocking(move || store.merge(kind, theirs.newer))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| format!("a peer's edits could not be kept: {err:#}"))?;
        tracing::info!(node = %there.name(), taken, kind = kind.what(), "edits taken from a peer");
        if taken > 0 {
            reach.links.owe_everyone(Debt::Edits);
        }
    }
    let edits = store.newer_than(kind, &theirs.stamps);
    if edits.is_empty() {
        return Ok(());
    }
    let push = ClientOp::ApplyEdits { kind, edits };
    let sent = reach.ask(there, push).await;
    sent.map(|_| ()).map_err(|err| err.to_string())
}
