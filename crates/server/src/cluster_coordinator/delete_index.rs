//! `DELETE /api/{index}` across the cluster: this node first, then every peer at once.
//!
//! **Every node records a drop, whether or not it held the index** (AA30). While it runs, writes
//! that read the schema before it are still on their way, sent by nodes it has not reached yet. A
//! node with no record of the drop took the schema they carry for the index's own, and the index
//! was back, with the documents of those writes, after a delete that had answered it was gone
//! everywhere. So the delete names the version to record it at, each node records it above the
//! schema it held as well, and those that recorded it lower than another are raised to the
//! highest: what one of them held, none of them takes again.
//!
//! **Run from the caller's task, not the coordinator's mailbox.** It was a handler, and it awaited
//! the local orchestrator's delete from inside that mailbox, while the orchestrator's own handlers
//! ask the coordinator (for peers, for shard assignments, to register a shard). A delete arriving
//! while the orchestrator was inside one of those left each actor waiting on the other,
//! permanently: neither ask has a timeout. The coordinator only hands over who to ask
//! ([`super::GetDeleteTargets`]), which it answers without waiting on anyone.

use std::sync::Arc;

use serde_json::Value as JsonValue;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::coordinator::converse_with_coordinator;
use super::link::Debt;
use super::schema_change::{Node, Reach};
use super::{DeleteTargets, PeersMissed};
use crate::node::{ClientOp, OrchestratorError};
use crate::remote_peer_pool::RemotePeerPool;

/// Delete `index` on this node and on every peer: with `delete_schema` the index itself, its drop
/// recorded at `dropped_at` or above, and without it its documents alone.
///
/// Answers an `OrchestratorError` rather than a `String`, so the outcome keeps its verdict. A
/// delete that could not reach one node leaves the index alive there and is worth retrying; a
/// delete the local node could not perform at all is not. Collapsed into one string both arrived
/// at the HTTP boundary as `500`, which reads as "this failed, and not because of you" for the one
/// case where a retry is exactly what the caller should do.
pub(crate) async fn delete_index_cluster(
    targets: DeleteTargets,
    index: String,
    delete_schema: bool,
    dropped_at: u64,
) -> Result<JsonValue, OrchestratorError> {
    let Some(local) = targets.local_orchestrator else {
        return Err(OrchestratorError::NotReady(
            "Local orchestrator not available".to_string(),
        ));
    };
    let (connected, away): (Vec<_>, Vec<_>) =
        targets.peers.into_iter().partition(|peer| peer.connected);
    let here = Node::Local(local);
    let peers = Reach {
        nodes: connected
            .iter()
            .map(|peer| Node::Peer(peer.node_id))
            .collect(),
        pool: targets.pool,
        links: targets.links,
    };
    info!(
        index = %index,
        delete_schema,
        peers = peers.nodes.len(),
        "Deleting an index on every node"
    );

    // This node first, so that the peers record the drop at least as high as it does.
    let delete = |dropped_at| ClientOp::DeleteIndex {
        index: index.clone(),
        delete_schema,
        dropped_at,
    };
    let answer = peers.ask(&here, delete(dropped_at)).await;
    let dropped_at = dropped_at.max(recorded_at(&answer).unwrap_or(0));
    let mut answers = vec![(here, answer)];
    answers.extend(peers.ask_all(&delete(dropped_at)).await);
    raise_to_the_highest(&peers, &index, &mut answers).await;

    let mut failed_here = None;
    let mut told = Vec::new();
    // A node that is away may hold the index and cannot be asked: the delete is not confirmed.
    let mut missed: Vec<(Uuid, String)> = away
        .into_iter()
        .map(|peer| (peer.node_id, "not connected".to_string()))
        .collect();
    for (node, answer) in answers {
        match (node, answer) {
            (Node::Local(_), answer) => failed_here = answer.err(),
            (Node::Peer(peer), Ok(_)) => told.push(peer),
            (Node::Peer(peer), Err(err)) => missed.push((peer, err.to_string())),
        }
    }
    for (peer, reason) in &missed {
        warn!(index = %index, node = %peer, reason = %reason, "An index was not deleted on a node");
    }
    // The records of a dropped index are compared again, which finishes the drop there: by this
    // node, and by those it told, which may be connected to one that it is not. A delete that keeps
    // the schema leaves no record to compare: that one is the caller's to send again.
    if delete_schema && !missed.is_empty() {
        let peers_missed: Vec<Uuid> = missed.iter().map(|(peer, _)| *peer).collect();
        for peer in &peers_missed {
            peers.links.owe(*peer, Debt::Schemas);
        }
        tell_of_missed(peers.pool.as_ref(), told, PeersMissed(peers_missed)).await;
    }

    // The local node's failure is returned as its own error, verdict intact: the caller asked
    // *this* node to delete an index and it could not, which is not a matter of reaching anyone
    // else. It comes first for the same reason — a local fault is the caller's answer even when
    // every peer succeeded.
    if let Some(err) = failed_here {
        // The peers may have dropped it, and their records finish it here.
        if delete_schema {
            peers.links.owe_everyone(Debt::Schemas);
        }
        return Err(err);
    }
    if missed.is_empty() {
        return Ok(serde_json::json!({
            "status": "success",
            // "across all nodes" read as a boast on a standalone node, which has one.
            // This says the same thing and stays true whatever the node count is.
            "message": "Index deleted everywhere it was held",
            "index": index,
            "delete_schema": delete_schema
        }));
    }

    // Deleted here, and not confirmed on a node that did not answer. Reported as unavailable
    // rather than as a server fault because the caller's next move is to retry: the delete is
    // idempotent, the existence check ahead of it looks cluster-wide, and once the node is back
    // the retry finishes the job. A `500` would have said the opposite.
    //
    // Deliberately conservative, and it cannot be otherwise: a node that did not answer cannot be
    // asked whether it held this index, so "unreachable" and "unreachable and holding it" are one
    // case here. Announcing success while a possible holder was never contacted is the worse
    // mistake. The retry then ends in a `404` when nothing is left, which is why the message says
    // so — being told to retry and then getting a `404` reads as a failure otherwise, when it is
    // the confirmation.
    //
    // A peer that ran the delete and refused it for its own reasons is folded in here too. Its
    // verdict is not carried through: what the caller needs to know is that the index may survive
    // somewhere, and that is the same either way. The reason is in the message and in the log.
    let reasons: Vec<String> = missed
        .into_iter()
        .map(|(peer, reason)| format!("node {peer}: {reason}"))
        .collect();
    Err(OrchestratorError::PeerUnreachable {
        // The reasons go last: each one is already a sentence about a node, so any phrasing that
        // reads them as a noun ("but <reason> could not be reached") comes out mangled.
        message: format!(
            "index '{index}' was deleted here, but the cluster could not confirm it is gone \
             everywhere; retry once the cluster is whole, and a 404 then means nothing is left to \
             delete. Unconfirmed: {}",
            reasons.join("; ")
        ),
    })
}

/// The version a node says it recorded the drop at; a node of 0.3 does not say.
fn recorded_at(answer: &Result<JsonValue, OrchestratorError>) -> Option<u64> {
    answer.as_ref().ok()?["dropped_at"].as_u64()
}

/// Raise every node that recorded the drop lower than another to the highest record. One that
/// could not be raised has not answered the delete: its answer becomes the reason.
async fn raise_to_the_highest(
    reach: &Reach,
    index: &str,
    answers: &mut [(Node, Result<JsonValue, OrchestratorError>)],
) {
    let highest = answers
        .iter()
        .filter_map(|(_, answer)| recorded_at(answer))
        .max()
        .unwrap_or(0);
    let raise = ClientOp::FinishDrop {
        index: index.to_string(),
        dropped_at: highest,
    };
    let lower = answers
        .iter_mut()
        .filter(|(_, answer)| recorded_at(answer).is_some_and(|at| at < highest));
    futures::future::join_all(lower.map(async |(node, answer)| {
        if let Err(err) = reach.ask(node, raise.clone()).await {
            *answer = Err(err);
        }
    }))
    .await;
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
