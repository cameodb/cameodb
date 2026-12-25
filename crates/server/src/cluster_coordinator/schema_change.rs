//! `PUT /api/{index}/_config` across the cluster: one decision, applied on every node.
//!
//! A schema change used to be applied by the node that received it, alone. Its peers kept the
//! schema and built columns they had, nothing reconciled the two afterwards, and each node
//! judged a retype by its own documents: a node holding none of the index accepted a change that
//! the node holding the data refused, leaving one field typed two ways across the cluster.
//!
//! Now the receiving node asks every node first ([`ClientOp::PrepareSchema`]) and decides once,
//! from all the answers: a version one past the highest any node holds, the owner the cluster
//! already recorded, and whether the change may go ahead — a change the built index would act
//! against is refused while the cluster holds any document of the index. Then every node stores
//! that one schema ([`ClientOp::ApplySchema`]).
//!
//! `PATCH /api/{index}/_schema` takes the same round ([`patch_schema_cluster`]): its flag edits
//! are made to the schema the cluster holds, and the result is declared like any other. Phase
//! one then confirms the cluster still holds what the edit was made to; if another change landed
//! first, the edit is made again on that one.
//!
//! The owner an index was created with is kept by every change but one: an adoption or a release
//! (R7, [`change_owner_cluster`]), made to the schema the cluster holds as a flag edit is.
//!
//! Run from the HTTP task, not the coordinator's mailbox, for the reason given on
//! [`super::delete_index_cluster`]: the coordinator hands over who to reach and this reaches them.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use kameo::actor::ActorRef;
use serde_json::Value as JsonValue;
use tokio::sync::watch;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::DeleteTargets;
use super::link::{Debt, Failing};
use crate::distributed::ClusterStatus;
use crate::node::{
    ClientOp, NodeOrchestrator, OrchestratorError, RemoteVerdict, SchemaApplied, SchemaReadiness,
};
use storage::{IndexSchema, SchemaFieldUpdate, SchemaRecord, SchemaVersion, count_drops};

/// How many times a change that finds its index held by another change asks again.
const BUSY_ATTEMPTS: u32 = 5;
/// The least a change waits before asking again, and the spread added at random: changes that
/// stepped back together ask again apart.
const BUSY_BACKOFF_MS: u64 = 50;
const BUSY_JITTER_MS: u64 = 200;
/// How many times a flag edit is made again on a schema that changed under it.
const MOVED_ATTEMPTS: u32 = 5;

/// A node a schema change reaches: this one, or a peer.
#[derive(Clone)]
pub(super) enum Node {
    Local(kameo::actor::ActorRef<NodeOrchestrator>),
    Peer(Uuid),
}

impl Node {
    pub(super) fn name(&self) -> String {
        match self {
            Node::Local(_) => "this node".to_string(),
            Node::Peer(id) => format!("node {id}"),
        }
    }
}

/// Every node, this one first, and how to reach the peers.
pub(super) struct Reach {
    pub(super) nodes: Vec<Node>,
    pub(super) pool: Option<std::sync::Arc<crate::remote_peer_pool::RemotePeerPool>>,
    /// Where a peer that was not reached is noted.
    pub(super) links: super::link::PeerLinks,
}

impl Reach {
    /// Ask one node, bounded by the peer timeout. A peer's own refusal keeps its verdict; a peer
    /// that could not be asked is `PeerUnreachable`.
    pub(super) async fn ask(
        &self,
        node: &Node,
        op: ClientOp,
    ) -> Result<JsonValue, OrchestratorError> {
        match node {
            Node::Local(orchestrator) => orchestrator.ask(op).await.map_err(|e| match e {
                kameo::error::SendError::HandlerError(err) => err,
                other => OrchestratorError::NotReady(format!(
                    "Failed to communicate with local orchestrator: {other}"
                )),
            }),
            Node::Peer(id) => {
                let Some(pool) = self.pool.as_ref() else {
                    return Err(OrchestratorError::PeerUnreachable {
                        message: format!("no remote peer pool on this node to reach node {id}"),
                    });
                };
                let id = *id;
                pool.converse(id, async {
                    let remote = crate::node::lookup_peer_orchestrator(pool, id).await?;
                    crate::node::remote_answer(remote.ask(&op).await)
                })
                .await
            }
        }
    }

    /// `node` may not have taken a schema the others hold: its records are compared with this
    /// node's again as soon as it answers.
    fn owe_schemas(&self, node: &Node) {
        if let Node::Peer(id) = node {
            self.links.owe(*id, Debt::Schemas);
        }
    }

    /// End `change`'s reservation of `index` on every node, for a change refused after phase
    /// one. Best effort: a node that does not hear it lets the reservation lapse.
    async fn release(&self, index: &str, change: Uuid) {
        let release = ClientOp::ReleaseSchemaChange {
            index: index.to_string(),
            change,
        };
        for (node, answer) in self.ask_all(&release).await {
            if let Err(err) = answer {
                warn!(index = %index, node = %node.name(), error = %err, "Schema change not released");
            }
        }
    }

    /// Finish on each of `missed` a drop of `index` recorded at `dropped_at` that it was down
    /// for — see [`ClientOp::FinishDrop`]. Every one or an error: a node that has not dropped
    /// keeps the old index's documents, and a schema applied over them would take them back.
    async fn finish_missed_drops(
        &self,
        index: &str,
        dropped_at: u64,
        missed: &[Node],
    ) -> Result<(), OrchestratorError> {
        let op = ClientOp::FinishDrop {
            index: index.to_string(),
            dropped_at,
        };
        let answers =
            futures::future::join_all(missed.iter().map(|node| self.ask(node, op.clone()))).await;
        let failed: Vec<String> = missed
            .iter()
            .zip(answers)
            .filter_map(|(node, answer)| answer.err().map(|err| format!("{}: {err}", node.name())))
            .collect();
        if failed.is_empty() {
            return Ok(());
        }
        Err(OrchestratorError::PeerUnreachable {
            message: format!(
                "index '{index}' was dropped while some nodes were down, and they could not be \
                 told to drop it too; retry once they answer. Not finished: {}",
                failed.join("; ")
            ),
        })
    }

    /// Ask every node at once; each answer beside the node it came from.
    pub(super) async fn ask_all(
        &self,
        op: &ClientOp,
    ) -> Vec<(Node, Result<JsonValue, OrchestratorError>)> {
        futures::future::join_all(
            self.nodes
                .iter()
                .map(|node| async move { (node.clone(), self.ask(node, op.clone()).await) }),
        )
        .await
    }
}

pub(super) fn decode<T: serde::de::DeserializeOwned>(
    node: &Node,
    value: JsonValue,
) -> Result<T, OrchestratorError> {
    serde_json::from_value(value).map_err(|e| OrchestratorError::PeerUnreachable {
        message: format!(
            "{} answered in a form this node cannot read ({e}); is it on an older build?",
            node.name()
        ),
    })
}

/// Whether a node's error answering a schema change is the caller's answer — a refusal no
/// retry changes — rather than a sign the node could not be asked.
///
/// Read by verdict, because that is all a peer's error keeps: it crosses the wire as
/// [`OrchestratorError::Remote`], whatever variant the peer raised, so matching the variant
/// recognised only this node's own refusals and sent a peer's 400 back as a 503.
fn refuses_the_change(err: &OrchestratorError) -> bool {
    matches!(
        err.verdict(),
        RemoteVerdict::BadRequest | RemoteVerdict::QuotaExceeded
    )
}

/// The answer to a change refused with nothing changed: the handler answers it `409`.
fn refused(index: &str, documents: u64, changes: &[String], reason: String) -> JsonValue {
    serde_json::json!({
        "acknowledged": false,
        "index": index,
        "documents": documents,
        "changes": changes,
        "reason": reason,
    })
}

/// Declare `schema` for `index` on every node of the cluster. See the module documentation.
///
/// `schema.tenant` is the calling key's, and is kept only when the index is new to the cluster.
/// Answers `{"acknowledged": true, …}` when every node stored it, `{"acknowledged": false, …}`
/// for a change refused with nothing changed, and `PeerUnreachable` (`503`) when a node could
/// not be reached — before anything was written, or after some nodes had stored it, which the
/// message says; the same request sent again finishes it.
pub(crate) async fn change_schema_cluster(
    targets: DeleteTargets,
    status: Option<ClusterStatus>,
    index: String,
    schema: IndexSchema,
) -> Result<JsonValue, OrchestratorError> {
    let reach = reach_to_change(&targets, status.as_ref(), &index)?;
    match run_change(&reach, &index, schema, None).await? {
        Step::Applied(done) => {
            let mut response = serde_json::json!({
                "acknowledged": true,
                "index": index,
                "version": done.version,
                "nodes": done.nodes,
                "field_names": done.field_names,
            });
            // Declared ahead of a built index holding documents: not searchable until rebuilt.
            if !done.unbuilt.is_empty() {
                response["pending_reindex_fields"] = serde_json::json!(done.unbuilt);
            }
            // Accepted over documents indexed the old way, which keep it until written again.
            if !done.new_writes.is_empty() {
                response["applies_to_new_writes"] = serde_json::json!(done.new_writes);
            }
            Ok(response)
        }
        Step::Unchanged {
            version,
            field_names,
        } => Ok(serde_json::json!({
            "acknowledged": true,
            "index": index,
            "version": version,
            "nodes": reach.nodes.len(),
            "field_names": field_names,
            "unchanged": true,
        })),
        Step::Refused(body) => Ok(body),
        Step::Moved { .. } => unreachable!("only an edit moves"),
    }
}

/// The indexes `tenant` owns on any node of the cluster, in name order.
///
/// An index a write made is held by the nodes its documents went to, so the node asked may hold
/// none of what the tenant owns. Every node answers, or this is an error (`503`): a node that
/// could not be asked may be the one that holds one.
pub(crate) async fn tenant_indexes_cluster(
    targets: DeleteTargets,
    status: Option<ClusterStatus>,
    tenant: &str,
) -> Result<Vec<String>, OrchestratorError> {
    let refusal = format!(
        "tenant '{tenant}' was not deleted: every node has to say which indexes it holds of the \
         tenant's"
    );
    let reach = reach_whole_cluster(&targets, status.as_ref(), &refusal)?;
    let mut owned = std::collections::BTreeSet::new();
    let listing = ClientOp::ListIndexes {
        include_data_size: false,
    };
    for (node, answer) in reach.ask_all(&listing).await {
        let listing = answer.map_err(|err| match node {
            Node::Local(_) => err,
            Node::Peer(_) => OrchestratorError::PeerUnreachable {
                message: format!("{refusal}, and {} did not: {err}", node.name()),
            },
        })?;
        owned.extend(names_owned_by(&listing, tenant));
    }
    Ok(owned.into_iter().collect())
}

/// The indexes one node's listing gives `tenant` as the owner of.
fn names_owned_by(listing: &JsonValue, tenant: &str) -> Vec<String> {
    listing["indexes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|index| index["tenant"].as_str() == Some(tenant))
        .filter_map(|index| index["name"].as_str().map(str::to_string))
        .collect()
}

/// [`reach_whole_cluster`], to change the schema of `index`.
fn reach_to_change(
    targets: &DeleteTargets,
    status: Option<&ClusterStatus>,
    index: &str,
) -> Result<Reach, OrchestratorError> {
    let refusal =
        format!("index '{index}' was not changed: a schema change has to reach every node");
    reach_whole_cluster(targets, status, &refusal)
}

/// Every node, this one first, when every configured member is connected; otherwise a `503`
/// that starts with `refusal`: what was not done, and why it takes every node.
fn reach_whole_cluster(
    targets: &DeleteTargets,
    status: Option<&ClusterStatus>,
    refusal: &str,
) -> Result<Reach, OrchestratorError> {
    let Some(local) = targets.local_orchestrator.clone() else {
        return Err(OrchestratorError::NotReady(
            "Local orchestrator not available".to_string(),
        ));
    };

    // Every configured member, connected, or nothing is changed: a node not asked keeps the old
    // schema, and the cluster is split until someone notices. Counted against the configured
    // membership, not the peers this node happens to know, as the schema canvass does.
    if let Some(status) = status.filter(|status| status.cluster_enabled) {
        let lost: Vec<String> = targets
            .peers
            .iter()
            .filter(|peer| !peer.connected)
            .map(|peer| format!("node {}", peer.node_id))
            .collect();
        if status.connected_nodes < status.total_nodes || !lost.is_empty() {
            return Err(OrchestratorError::PeerUnreachable {
                message: format!(
                    "{refusal}, and only {} of {} cluster nodes are connected{}. Retry once the \
                     cluster is whole",
                    status.connected_nodes,
                    status.total_nodes,
                    if lost.is_empty() {
                        String::new()
                    } else {
                        format!(" ({} lost)", lost.join(", "))
                    }
                ),
            });
        }
    }
    Ok(Reach {
        nodes: std::iter::once(Node::Local(local))
            .chain(targets.peers.iter().map(|peer| Node::Peer(peer.node_id)))
            .collect(),
        pool: targets.pool.clone(),
        links: targets.links.clone(),
    })
}

/// What one round of a schema change came to.
enum Step {
    /// Stored on every node.
    Applied(Done),
    /// Refused with nothing changed; the body says why, and the handler answers it `409`.
    Refused(JsonValue),
    /// The cluster holds another schema than the edit was made to: the round was released, and
    /// the caller sends `proposal`, the edit made again to `held`.
    Moved {
        held: Box<IndexSchema>,
        proposal: Box<IndexSchema>,
    },
    /// Every node already holds the schema the change asks for, at this version; nothing was
    /// written.
    Unchanged {
        version: u64,
        field_names: Vec<String>,
    },
}

/// A change every node stored.
struct Done {
    version: u64,
    nodes: usize,
    field_names: Vec<String>,
    /// Fields marked indexed that a node holding documents has no column for yet.
    unbuilt: Vec<String>,
    /// Changes that keep a populated column and apply to documents written from now on: see
    /// [`storage::SchemaChange::new_writes`].
    new_writes: Vec<String>,
}

/// One round of a schema change: phase one on every node, the decision, phase two. With `edit`,
/// `schema` is that edit made to the schema the caller last saw, and phase one confirms it is
/// still the edit made to the schema the cluster holds — [`Step::Moved`] when it is not.
async fn run_change(
    reach: &Reach,
    index: &str,
    mut schema: IndexSchema,
    edit: Option<Edit<'_>>,
) -> Result<Step, OrchestratorError> {
    let index = index.to_string();

    // Phase one: what every node holds, and what the change would ask of it. Each node
    // reserves the index for this change until it is applied or released.
    let change = Uuid::new_v4();
    let tenant = schema.tenant.clone();
    let prepare = ClientOp::PrepareSchema {
        index: index.clone(),
        schema: schema.clone(),
        change,
    };
    let mut attempt = 0;
    let readiness = loop {
        attempt += 1;
        let mut readiness: Vec<(Node, SchemaReadiness)> = Vec::new();
        let mut unreachable = Vec::new();
        for (node, answer) in reach.ask_all(&prepare).await {
            match answer.and_then(|value| decode::<SchemaReadiness>(&node, value)) {
                Ok(ready) => readiness.push((node, ready)),
                // This node's own refusal — a field the declaration lacks, a tokenizer it
                // cannot build — is the caller's answer, verdict intact.
                Err(err) if matches!(node, Node::Local(_)) => {
                    reach.release(&index, change).await;
                    return Err(err);
                }
                // A peer's own refusal is the caller's answer too — a tokenizer an older build
                // cannot build is a 400, which no retry once the cluster is whole would change.
                Err(err) if refuses_the_change(&err) => {
                    reach.release(&index, change).await;
                    return Err(err);
                }
                Err(OrchestratorError::PeerUnreachable { message }) => unreachable.push(message),
                Err(err) => unreachable.push(format!("{}: {err}", node.name())),
            }
        }
        if !unreachable.is_empty() {
            reach.release(&index, change).await;
            return Err(OrchestratorError::PeerUnreachable {
                message: format!(
                    "index '{index}' was not changed: not every node could be asked. Retry once \
                     the cluster is whole. Not asked: {}",
                    unreachable.join("; ")
                ),
            });
        }
        // A node still holding the index at or below a drop the others recorded was down for
        // that drop. It drops now, and the round is asked again: a change made over its schema
        // would bring the dropped index back.
        let counted = count_drops(
            readiness.iter().filter_map(|(node, ready)| {
                ready
                    .current
                    .as_ref()
                    .map(|current| (node.clone(), current))
            }),
            0,
        );
        if !counted.missed.is_empty() {
            reach.release(&index, change).await;
            reach
                .finish_missed_drops(&index, counted.dropped_at, &counted.missed)
                .await?;
            if attempt >= BUSY_ATTEMPTS {
                return Err(OrchestratorError::PeerUnreachable {
                    message: format!(
                        "index '{index}' was not changed: nodes kept answering with an index \
                         that was dropped. Retry"
                    ),
                });
            }
            continue;
        }
        if !readiness.iter().any(|(_, ready)| ready.busy) {
            break readiness;
        }
        // Another change holds the index on some node. Two changes sent at once each reach
        // their own node first and find the other on the rest, so both step back here; each
        // waits a different while and asks again, and one goes first. The second then applies
        // on top of it, at the next version, and both callers are told the truth.
        reach.release(&index, change).await;
        if attempt >= BUSY_ATTEMPTS {
            return Ok(Step::Refused(refused(
                &index,
                0,
                &[],
                format!(
                    "another change to index '{index}' is being applied right now; nothing \
                     was changed. Read the schema again (GET /api/{index}/_config) and send \
                     this change again if it is still wanted"
                ),
            )));
        }
        let jitter = BUSY_BACKOFF_MS + (Uuid::new_v4().as_u128() % BUSY_JITTER_MS as u128) as u64;
        tokio::time::sleep(std::time::Duration::from_millis(jitter)).await;
    };

    // A node on a build that does not know ghost fields would read this schema without them and
    // build a plain column that is never fed — and hash it differently, so the cluster would
    // reconcile it again and again. Refused until every node knows them.
    if schema.has_ghost_fields() {
        let behind: Vec<String> = readiness
            .iter()
            .filter(|(_, ready)| !ready.features.iter().any(|feature| feature == "ghost"))
            .map(|(node, _)| node.name())
            .collect();
        if !behind.is_empty() {
            reach.release(&index, change).await;
            return Err(OrchestratorError::Validation(format!(
                "index '{index}' was not changed: it declares ghost fields, and {} run a build \
                 that does not know them. Upgrade every node first",
                behind.join(", ")
            )));
        }
    }

    // Likewise json paths: an older build reads the field as the words of its value alone, so
    // its shards would answer no path and hash the schema differently.
    if schema.declares_json_paths() {
        let behind: Vec<String> = readiness
            .iter()
            .filter(|(_, ready)| !ready.features.iter().any(|feature| feature == "json_paths"))
            .map(|(node, _)| node.name())
            .collect();
        if !behind.is_empty() {
            reach.release(&index, change).await;
            return Err(OrchestratorError::Validation(format!(
                "index '{index}' was not changed: it declares a json field that indexes paths, \
                 and {} run a build that does not know them. Upgrade every node first, or \
                 declare the json fields with \"paths\": false",
                behind.join(", ")
            )));
        }
    }

    // Likewise ghost functions: an older build refuses a ghost naming them, so it could not read
    // the schema at all, let alone fill the column as the others do.
    if schema.declares_ghost_functions() {
        let behind: Vec<String> = readiness
            .iter()
            .filter(|(_, ready)| !ready.features.iter().any(|feature| feature == "ghost_fn"))
            .map(|(node, _)| node.name())
            .collect();
        if !behind.is_empty() {
            reach.release(&index, change).await;
            return Err(OrchestratorError::Validation(format!(
                "index '{index}' was not changed: it declares a ghost with functions (\"fn\"), \
                 and {} run a build that does not know them. Upgrade every node first",
                behind.join(", ")
            )));
        }
    }

    // One version for every node: one past the highest any node holds, a dropped index's record
    // included, so the declaration is newer than everything the cluster has seen.
    let highest = readiness
        .iter()
        .filter_map(|(_, ready)| ready.current.as_ref().map(|current| current.version))
        .max()
        .unwrap_or(0);
    schema.version = highest.saturating_add(1);
    // The schema the cluster holds now, as it settles a disagreement: newest, then the tie-break.
    // No node holds a schema a drop overtook: the loop above finished those drops first.
    let held = readiness
        .iter()
        .filter_map(|(_, ready)| ready.current.clone())
        .filter(|current| current.state != storage::SchemaState::Dropped)
        .reduce(NodeOrchestrator::preferred_schema);
    if let Some(edit) = edit {
        // The edit is made to the schema the cluster holds now. When that is not what it was
        // made to, the round is given up and the caller sends the edit made again.
        let Some(view) = held_view(&readiness) else {
            reach.release(&index, change).await;
            return Err(OrchestratorError::Storage(
                storage::StoreError::IndexNotFound(index.clone()),
            ));
        };
        let edited = match edit.apply(&view) {
            Ok(edited) => edited,
            Err(err) => {
                reach.release(&index, change).await;
                return Err(err);
            }
        };
        let proposal = match edited {
            Edited::Unknown(outcome) => {
                reach.release(&index, change).await;
                return Ok(Step::Refused(NodeOrchestrator::schema_update_response(
                    &index, &outcome,
                )));
            }
            Edited::Refused(reason) => {
                reach.release(&index, change).await;
                return Ok(Step::Refused(refused(&index, 0, &[], reason)));
            }
            Edited::Proposal(proposal, _) => proposal,
        };
        let fingerprint = proposal.calculate_fingerprint();
        // The owner is outside the fingerprint, so an edit that moves it compares it too.
        let owner_moved = edit.sets_owner() && proposal.tenant != schema.tenant;
        if fingerprint != schema.calculate_fingerprint() || owner_moved {
            reach.release(&index, change).await;
            return Ok(Step::Moved {
                held: Box::new(view),
                proposal,
            });
        }
        // Every node holds it already, at one version: nothing to write, and no version to
        // spend. The same schema at two versions is applied again, so the nodes agree on the
        // version too — a search compares both.
        let holds_view = |current: &IndexSchema| {
            !current.records_drop()
                && current.version == view.version
                && current.calculate_fingerprint() == fingerprint
                && (!edit.sets_owner() || current.tenant == schema.tenant)
        };
        if readiness
            .iter()
            .all(|(_, ready)| !ready.uneven && ready.current.as_ref().is_some_and(holds_view))
        {
            reach.release(&index, change).await;
            return Ok(Step::Unchanged {
                version: view.version,
                field_names: NodeOrchestrator::sorted_field_names(&view),
            });
        }
        // Every node holding the index holds it already, and the rest hold none yet — an index
        // just created, not yet asked for there. Nothing changes; those nodes take it up at its
        // version, which a version past it would announce as a change the index never had.
        if readiness.iter().all(|(_, ready)| {
            ready
                .current
                .as_ref()
                .is_none_or(|current| current.records_drop() || holds_view(current))
        }) {
            schema.version = view.version;
        }
    } else if let Some(held) = held.as_ref()
        && readiness.iter().all(|(_, ready)| {
            ready.unchanged
                && !ready.uneven
                && ready
                    .current
                    .as_ref()
                    .is_some_and(|current| current.version == held.version)
        })
    {
        // A declaration every node already holds, at one version — the same schema declared
        // again. Nothing is written, and no version is spent on it.
        reach.release(&index, change).await;
        return Ok(Step::Unchanged {
            version: held.version,
            field_names: NodeOrchestrator::sorted_field_names(held),
        });
    }
    // The owner is recorded once, by whoever created the index. A re-declaration keeps it, so
    // updating with an admin key (which carries no tenant) cannot unstamp an index and hand its
    // owner their quota back. An owner edit (R7) is the one change that moves it.
    let minting = held.is_none();
    let sets_owner = edit.is_some_and(Edit::sets_owner);
    if let Some(held) = held.as_ref() {
        if !sets_owner {
            schema.tenant = held.tenant.clone();
        }
    } else if let Some(detail) = readiness
        .iter()
        .find_map(|(_, ready)| ready.quota_exceeded.clone())
    {
        reach.release(&index, change).await;
        return Err(OrchestratorError::QuotaExceeded {
            tenant: tenant.unwrap_or_default(),
            detail,
        });
    }

    let documents: u64 = readiness.iter().map(|(_, ready)| ready.documents).sum();
    let mut conflicts: Vec<String> = readiness
        .iter()
        .flat_map(|(_, ready)| ready.conflicts.iter().cloned())
        .collect();
    conflicts.sort();
    conflicts.dedup();
    if documents > 0 && !conflicts.is_empty() {
        let holders: Vec<String> = readiness
            .iter()
            .filter(|(_, ready)| ready.documents > 0)
            .map(|(node, ready)| format!("{} {}", node.name(), ready.documents))
            .collect();
        reach.release(&index, change).await;
        return Ok(Step::Refused(refused(
            &index,
            documents,
            &conflicts,
            format!(
                "index '{index}' holds {documents} documents ({}), and its built index cannot \
                 change under them: {}. Delete its documents (DELETE /api/{index} without \
                 delete_schema keeps the schema), apply this schema, then load again",
                holders.join(", "),
                conflicts.join("; ")
            ),
        )));
    }

    // Phase two: every node stores the one schema. This node first, so a refusal of its own —
    // the quota, re-checked where mints are serialised — stops the change before any peer
    // takes it.
    info!(
        index = %index,
        version = schema.version,
        nodes = reach.nodes.len(),
        minting,
        "Applying a schema change on every node"
    );
    let apply = |check_quota: bool| ClientOp::ApplySchema {
        index: index.clone(),
        schema: schema.clone(),
        check_quota,
        change,
    };
    let local_node = reach.nodes[0].clone();
    let local_answer = match reach
        .ask(&local_node, apply(minting || sets_owner))
        .await
        .and_then(|value| decode::<SchemaApplied>(&local_node, value))
    {
        Ok(answer) => answer,
        Err(err) => {
            reach.release(&index, change).await;
            return Err(err);
        }
    };
    let peers = Reach {
        nodes: reach.nodes[1..].to_vec(),
        pool: reach.pool.clone(),
        links: reach.links.clone(),
    };
    let mut outcomes: Vec<(Node, Result<SchemaApplied, OrchestratorError>)> =
        vec![(local_node, Ok(local_answer))];
    outcomes.extend(
        peers
            .ask_all(&apply(false))
            .await
            .into_iter()
            .map(|(node, answer)| {
                let decoded = answer.and_then(|value| decode::<SchemaApplied>(&node, value));
                (node, decoded)
            }),
    );

    let mut applied = Vec::new();
    let mut superseded = Vec::new();
    let mut arrived = 0u64;
    let mut late_conflicts = Vec::new();
    let mut unconfirmed = Vec::new();
    let mut field_names = Vec::new();
    for (node, outcome) in outcomes {
        match outcome {
            Ok(outcome) if outcome.applied => {
                if field_names.is_empty() {
                    field_names = outcome.field_names;
                }
                applied.push(node);
            }
            Ok(outcome) if outcome.superseded => superseded.push(node.name()),
            Ok(outcome) => {
                arrived += outcome.arrived;
                late_conflicts.extend(outcome.conflicts);
            }
            Err(err) => {
                reach.owe_schemas(&node);
                unconfirmed.push(format!("{}: {err}", node.name()));
            }
        }
    }

    // Documents reached the index between the two phases, and the change conflicts with them.
    // The nodes that took it are put back: the schema the cluster held, at a newer version
    // still, so every node agrees on it. They were empty a moment ago, so building them again
    // costs nothing; a node that has taken documents meanwhile refuses, and says so in its log.
    if arrived > 0 {
        late_conflicts.sort();
        late_conflicts.dedup();
        if let Some(mut previous) = held {
            previous.version = schema.version.saturating_add(1);
            let restore = ClientOp::ApplySchema {
                index: index.clone(),
                schema: previous,
                check_quota: false,
                change: Uuid::new_v4(),
            };
            for (node, answer) in reach.ask_all(&restore).await {
                if let Err(err) = answer {
                    reach.owe_schemas(&node);
                    warn!(
                        index = %index,
                        node = %node.name(),
                        error = %err,
                        "A refused schema change could not be undone on this node"
                    );
                }
            }
        } else {
            // New to the cluster, so there is nothing to put back: some nodes took it, and those
            // the documents reached hold what those taught them.
            reach.links.owe_everyone(Debt::Schemas);
        }
        return Ok(Step::Refused(refused(
            &index,
            arrived,
            &late_conflicts,
            format!(
                "{arrived} documents reached index '{index}' while its schema was changing, and \
                 its built index cannot change under them: {}. The schema is unchanged; delete \
                 its documents (DELETE /api/{index} without delete_schema keeps the schema), \
                 apply this schema, then load again",
                late_conflicts.join("; ")
            ),
        )));
    }

    // Another change to the same index was applied at the same time, and the cluster prefers
    // it. Every node ends on that one — the rule is the same everywhere, whichever change
    // reached a node first — so this one is reported as not taken, rather than half taken.
    if !superseded.is_empty() {
        return Ok(Step::Refused(refused(
            &index,
            0,
            &[],
            format!(
                "another change to index '{index}' was applied at the same time and takes \
                 precedence ({} kept it). Read the schema again (GET /api/{index}/_config) and \
                 send the change again if it is still wanted",
                superseded.join(", ")
            ),
        )));
    }

    if !unconfirmed.is_empty() {
        // A node that is alive but did not confirm still holds the reservation; let it go now
        // rather than at its expiry, so the retry the message asks for is not answered busy.
        reach.release(&index, change).await;
        return Err(OrchestratorError::PeerUnreachable {
            message: format!(
                "index '{index}' schema version {} is stored on {} of {} nodes, and not \
                 confirmed on the rest. Send the same request again once the cluster is whole \
                 to finish it. Unconfirmed: {}",
                schema.version,
                applied.len(),
                reach.nodes.len(),
                unconfirmed.join("; ")
            ),
        });
    }

    let mut unbuilt: Vec<String> = readiness
        .iter()
        .filter(|(_, ready)| ready.documents > 0)
        .flat_map(|(_, ready)| ready.unbuilt.iter().cloned())
        .collect();
    unbuilt.sort();
    unbuilt.dedup();
    // Said only where documents are: an empty index has nothing written before the change.
    let new_writes = match held.as_ref() {
        Some(held) if documents > 0 => held
            .rebuild_changes(&schema)
            .into_iter()
            .filter(|change| change.new_writes)
            .map(|change| change.what)
            .collect(),
        _ => Vec::new(),
    };
    Ok(Step::Applied(Done {
        version: schema.version,
        nodes: applied.len(),
        field_names,
        unbuilt,
        new_writes,
    }))
}

/// The schema the cluster holds, as an edit is made to it: the one it prefers, with every field
/// some node learned from a write and the preferred one lacks. Made to the preferred schema
/// alone, an edit stored on every node would drop such a field from the nodes that hold it.
fn held_view(readiness: &[(Node, SchemaReadiness)]) -> Option<IndexSchema> {
    merged_view(
        readiness
            .iter()
            .filter_map(|(_, ready)| ready.current.as_ref()),
    )
}

/// [`held_view`] over the schemas themselves, a dropped index's record left out. Drops are
/// counted before this is asked: no schema a drop removed is among them.
fn merged_view<'a>(schemas: impl Iterator<Item = &'a IndexSchema>) -> Option<IndexSchema> {
    let held: Vec<&IndexSchema> = schemas.filter(|current| !current.records_drop()).collect();
    let mut view = held
        .iter()
        .map(|current| (*current).clone())
        .reduce(NodeOrchestrator::preferred_schema)?;
    for current in held {
        merge_learned(&mut view, current);
    }
    Some(view)
}

/// Bring into `into` what `from` learned from writes: a learned field `into` lacks, and a wider
/// type for a learned field both hold without a column. A field `into` declared is left as
/// declared, and a declared field it lacks stays absent. Whether anything changed.
pub(crate) fn merge_learned(into: &mut IndexSchema, from: &IndexSchema) -> bool {
    let mut changed = false;
    for (name, field) in &from.fields {
        match into.fields.get_mut(name) {
            // Only a learned one: a declared field `into` lacks was removed on purpose.
            None if field.learned && !field.indexed => {
                into.fields.insert(name.clone(), field.clone());
                changed = true;
            }
            None => {}
            Some(held) if held.learned && !held.indexed && field.learned && !field.indexed => {
                let joined = held.field_type.widened(&field.field_type);
                if joined != held.field_type {
                    held.retype_learned(joined);
                    changed = true;
                }
            }
            Some(_) => {}
        }
    }
    changed
}

/// A `PATCH /_schema`: `indexed` flags, and the fields an unqualified term searches.
#[derive(Debug, Clone)]
pub(crate) struct FieldEdit {
    pub(crate) field_updates: BTreeMap<String, bool>,
    /// `Some(vec![])` clears the declaration; `None` leaves it as it is.
    pub(crate) default_fields: Option<Vec<String>>,
}

/// The one change that moves an index's owner (R7). Every other change keeps the owner the
/// cluster recorded when the index was created; this one is made to the schema the cluster
/// holds, like a flag edit, and changes `tenant` alone.
#[derive(Debug, Clone)]
pub(crate) enum OwnerChange {
    /// Give an index no tenant owns to this tenant.
    Adopt(String),
    /// Take an index from this tenant, leaving it owned by nobody.
    Release(String),
}

impl OwnerChange {
    /// The owner the index has once the change is made.
    pub(crate) fn owner_after(&self) -> Option<&str> {
        match self {
            OwnerChange::Adopt(tenant) => Some(tenant),
            OwnerChange::Release(_) => None,
        }
    }

    /// This change made to `held`. One already made leaves `held` as it is; an index another
    /// tenant owns is refused, since a transfer is a release and then an adoption, two steps
    /// each with its own record.
    fn apply(&self, held: &IndexSchema) -> Edited {
        let mut next = held.clone();
        match (self, held.tenant.as_deref()) {
            (OwnerChange::Adopt(tenant), None) => next.tenant = Some(tenant.clone()),
            (OwnerChange::Release(tenant), Some(owner)) if owner == tenant => next.tenant = None,
            (OwnerChange::Adopt(tenant), Some(owner)) if owner == tenant => {}
            (OwnerChange::Release(_), None) => {}
            (OwnerChange::Adopt(tenant), Some(owner)) => {
                return Edited::Refused(format!(
                    "the index is owned by tenant '{owner}'; release it from '{owner}' first \
                     (DELETE /_tenants/{owner}/indexes/{{index}}), then adopt it into '{tenant}'"
                ));
            }
            (OwnerChange::Release(tenant), Some(owner)) => {
                return Edited::Refused(format!(
                    "the index is owned by tenant '{owner}', not '{tenant}'"
                ));
            }
        }
        Edited::Proposal(Box::new(next), SchemaFieldUpdate::default())
    }
}

/// What a round edits in the schema the cluster holds.
#[derive(Clone, Copy)]
enum Edit<'a> {
    /// `PATCH /_schema`'s flags and default fields, and the reconciler's empty edit.
    Fields(&'a FieldEdit),
    /// The owner (R7).
    Owner(&'a OwnerChange),
}

impl Edit<'_> {
    fn apply(self, held: &IndexSchema) -> Result<Edited, OrchestratorError> {
        match self {
            Edit::Fields(edit) => edit.apply(held),
            Edit::Owner(change) => Ok(change.apply(held)),
        }
    }

    fn sets_owner(self) -> bool {
        matches!(self, Edit::Owner(_))
    }
}

/// An edit made to a schema.
enum Edited {
    /// The schema the edit leaves, and which flags it changed.
    Proposal(Box<IndexSchema>, SchemaFieldUpdate),
    /// It names fields the schema does not have; nothing is changed.
    Unknown(SchemaFieldUpdate),
    /// It cannot be made to this schema, for the reason given; nothing is changed.
    Refused(String),
}

impl FieldEdit {
    /// This edit made to `held`. A default-field list the result would get wrong — a name it
    /// lacks, or a field the same edit stops indexing — is refused `400`.
    fn apply(&self, held: &IndexSchema) -> Result<Edited, OrchestratorError> {
        let mut next = held.clone();
        let mut outcome = SchemaFieldUpdate::default();
        for (name, indexed) in &self.field_updates {
            match next.fields.get_mut(name) {
                None => outcome.unknown.push(name.clone()),
                Some(field) if field.indexed == *indexed => outcome.unchanged.push(name.clone()),
                Some(field) => {
                    field.indexed = *indexed;
                    // An indexed field is pinned to its column: no longer learned, so turning
                    // it off again later does not let it widen over a column that exists.
                    if *indexed {
                        field.learned = false;
                    }
                    outcome.applied.push(name.clone());
                }
            }
        }
        if !outcome.unknown.is_empty() {
            return Ok(Edited::Unknown(outcome));
        }
        if let Some(list) = &self.default_fields {
            next.default_fields = (!list.is_empty()).then(|| list.clone());
        }
        // Indexing a ghost's source can make a ghost with no condition build the source's own
        // column a second time.
        if next.has_ghost_fields() && !outcome.applied.is_empty() {
            next.validate_ghosts()
                .map_err(OrchestratorError::Validation)?;
        }
        if self.default_fields.is_some() || self.field_updates.values().any(|indexed| !indexed) {
            next.validate_default_fields().map_err(|reason| {
                OrchestratorError::Validation(if self.default_fields.is_some() {
                    reason
                } else {
                    format!(
                        "{reason}; it is listed in default_fields, so remove it from the list \
                         first, or in the same request"
                    )
                })
            })?;
        }
        Ok(Edited::Proposal(Box::new(next), outcome))
    }
}

/// What an edit came to across the cluster.
enum EditOutcome {
    /// Every node holds the edited schema, at `version`, stored by `nodes` of them — or held it
    /// already, in which case nothing was written. `outcome` is what the edit changed.
    Done {
        outcome: SchemaFieldUpdate,
        version: u64,
        nodes: usize,
        /// Every node held it already, and nothing was written.
        unchanged: bool,
    },
    /// Refused with nothing changed; the body says why.
    Refused(JsonValue),
}

/// Make `edit` to the schema the cluster holds, starting from `base`, and apply it on every node;
/// made again on whatever landed first, up to [`MOVED_ATTEMPTS`] times.
async fn run_edit(
    reach: &Reach,
    index: &str,
    base: IndexSchema,
    edit: Edit<'_>,
) -> Result<EditOutcome, OrchestratorError> {
    let mut proposal = match edit.apply(&base)? {
        Edited::Proposal(proposal, _) => proposal,
        Edited::Unknown(outcome) => {
            return Ok(EditOutcome::Refused(
                NodeOrchestrator::schema_update_response(index, &outcome),
            ));
        }
        Edited::Refused(reason) => {
            return Ok(EditOutcome::Refused(refused(index, 0, &[], reason)));
        }
    };
    let mut held = base;
    for _ in 0..MOVED_ATTEMPTS {
        // What the edit changes, against the schema it was last made to.
        let Edited::Proposal(_, mut outcome) = edit.apply(&held)? else {
            unreachable!("made to this schema already");
        };
        match run_change(reach, index, (*proposal).clone(), Some(edit)).await? {
            Step::Applied(done) => {
                outcome.pending_reindex = done
                    .unbuilt
                    .into_iter()
                    .filter(|name| outcome.applied.contains(name))
                    .collect();
                return Ok(EditOutcome::Done {
                    outcome,
                    version: done.version,
                    nodes: done.nodes,
                    unchanged: false,
                });
            }
            Step::Unchanged { version, .. } => {
                // Already held everywhere: whatever this request asked is already so.
                outcome.unchanged.append(&mut outcome.applied);
                outcome.unchanged.sort();
                return Ok(EditOutcome::Done {
                    outcome,
                    version,
                    nodes: reach.nodes.len(),
                    unchanged: true,
                });
            }
            Step::Refused(body) => return Ok(EditOutcome::Refused(body)),
            Step::Moved {
                held: now,
                proposal: next,
            } => {
                held = *now;
                proposal = next;
            }
        }
    }
    Ok(EditOutcome::Refused(refused(
        index,
        0,
        &[],
        format!(
            "index '{index}' kept changing while this edit was being applied; nothing was \
             changed. Read the schema again (GET /api/{index}/_config) and send the edit again \
             if it is still wanted"
        ),
    )))
}

/// Apply `edit` to `index` on every node of the cluster. See the module documentation.
///
/// `base` is the schema the cluster held when the request arrived, which the first round edits.
/// Answers as `PATCH /_schema` always has — `updated_fields`, `unchanged_fields`, and
/// `pending_reindex_fields` with a note for a field marked indexed that a node holding documents
/// has no column for — plus the `version` and the `nodes` that stored it.
pub(crate) async fn patch_schema_cluster(
    targets: DeleteTargets,
    status: Option<ClusterStatus>,
    index: String,
    base: IndexSchema,
    edit: FieldEdit,
) -> Result<JsonValue, OrchestratorError> {
    let reach = reach_to_change(&targets, status.as_ref(), &index)?;
    match run_edit(&reach, &index, base, Edit::Fields(&edit)).await? {
        EditOutcome::Refused(body) => Ok(body),
        EditOutcome::Done {
            outcome,
            version,
            nodes,
            ..
        } => {
            let mut response = NodeOrchestrator::schema_update_response(&index, &outcome);
            if let Some(list) = &edit.default_fields {
                response["default_fields"] = if list.is_empty() {
                    JsonValue::Null
                } else {
                    serde_json::json!(list)
                };
            }
            response["version"] = serde_json::json!(version);
            response["nodes"] = serde_json::json!(nodes);
            Ok(response)
        }
    }
}

/// Move `index`'s owner on every node of the cluster (R7): see [`OwnerChange`].
///
/// `base` is the schema the cluster held when the request arrived, which the first round edits.
/// The coordinating node checks an adoption against the tenant's `max_indexes` and `max_bytes`
/// where its mints are serialised. Answers `{"acknowledged": true, "index", "tenant",
/// "version", "nodes", "unchanged"}`, `{"acknowledged": false, "reason", …}` for a change
/// refused with nothing changed, and `PeerUnreachable` (`503`) as a schema change does.
pub(crate) async fn change_owner_cluster(
    targets: DeleteTargets,
    status: Option<ClusterStatus>,
    index: String,
    base: IndexSchema,
    change: OwnerChange,
) -> Result<JsonValue, OrchestratorError> {
    let reach = reach_to_change(&targets, status.as_ref(), &index)?;
    match run_edit(&reach, &index, base, Edit::Owner(&change)).await? {
        EditOutcome::Refused(body) => Ok(body),
        EditOutcome::Done {
            version,
            nodes,
            unchanged,
            ..
        } => {
            info!(index = %index, tenant = ?change.owner_after(), version, unchanged, "Index owner set");
            Ok(serde_json::json!({
                "acknowledged": true,
                "index": index,
                "tenant": change.owner_after(),
                "version": version,
                "nodes": nodes,
                "unchanged": unchanged,
            }))
        }
    }
}

/// How long a reconcile waits before a round, so a burst of writes teaching the same fields is
/// agreed in one round rather than one per batch.
const RECONCILE_SETTLE: Duration = Duration::from_millis(250);
/// The wait after a round that failed, doubled up to the longest for each that follows it.
const RECONCILE_RETRY_FIRST: Duration = Duration::from_secs(1);
const RECONCILE_RETRY_MAX: Duration = Duration::from_secs(30);

/// Agreement on what writes taught the nodes, one index at a time.
///
/// A field that first arrives after an index exists is learned by whichever node receives it,
/// typed by the values that node saw. Each node that learns one asks for a round here: the
/// schema every node holds, merged — every learned field, at the type joining what each node
/// saw — is applied on every node as an empty edit, at one new version. Requests for an index
/// already in a round mark it to run once more after, so a burst of writes costs one or two
/// rounds, not one per batch. Run on a spawned task, never in an orchestrator's mailbox: a round
/// asks every orchestrator, this node's included.
///
/// It ends when the nodes agree and not before: no later event would start it again (AA18).
#[derive(Debug, Default)]
pub(crate) struct SchemaReconciler {
    /// Indexes with a reconcile running, and whether another was asked for meanwhile.
    pending: std::sync::Mutex<HashMap<String, bool>>,
}

impl SchemaReconciler {
    /// Ask for a round for `index`; a reconcile is started unless one is running.
    pub(crate) fn request(
        self: &Arc<Self>,
        index: &str,
        coordinator: ActorRef<super::ClusterCoordinator>,
    ) {
        {
            let mut pending = self.pending();
            if let Some(again) = pending.get_mut(index) {
                *again = true;
                return;
            }
            pending.insert(index.to_string(), false);
        }
        let reconciler = Arc::clone(self);
        let index = index.to_string();
        tokio::spawn(async move {
            loop {
                // No answer is a node that is stopping: started again, it compares its records
                // with every peer it meets.
                if let Ok(targets) = coordinator.ask(super::GetDeleteTargets).await {
                    let round = || reconcile_once(&coordinator, &index);
                    until_agreed(&index, targets.links.meetings(), round).await;
                }
                let mut pending = reconciler.pending();
                if pending.get(&index) == Some(&true) {
                    pending.insert(index.clone(), false);
                    continue;
                }
                pending.remove(&index);
                break;
            }
        });
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, bool>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a round of a reconcile that did not fail came to.
#[derive(Debug, Clone, Copy)]
enum Round {
    /// The merged schema is stored on every node, at this version.
    Agreed(u64),
    /// There was nothing to do: no index, or every node holds the same already.
    Alike,
    /// A member is not connected, and it takes every one of them.
    Apart,
}

/// Rounds until one finds the nodes agreed: waiting longer after each that failed, and for as long
/// as it takes while a member is away. A peer that connects ends either wait. One more request does
/// not: every search of an index whose schemas cannot be brought together makes one.
async fn until_agreed<F, Fut>(index: &str, mut meetings: watch::Receiver<u64>, round: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Round, String>>,
{
    let mut wait = RECONCILE_RETRY_FIRST;
    let mut failing: Option<Failing> = None;
    loop {
        tokio::time::sleep(RECONCILE_SETTLE).await;
        // Marked before the round: a peer that connects while it runs is a reason for another.
        meetings.mark_unchanged();
        let reason = match round().await {
            Ok(Round::Agreed(version)) => {
                info!(index = %index, version, "Learned fields agreed across the cluster");
                return;
            }
            Ok(Round::Alike) => return,
            Ok(Round::Apart) => {
                debug!(index = %index, "Learned fields wait for a member that is not connected");
                (wait, failing) = (RECONCILE_RETRY_FIRST, None);
                if meetings.changed().await.is_err() {
                    return;
                }
                continue;
            }
            Err(reason) => reason,
        };
        debug!(index = %index, reason = %reason, "Learned fields not agreed yet");
        if failing.get_or_insert_with(Failing::now).is_to_be_said() {
            warn!(
                index = %index,
                reason = %reason,
                "The nodes hold different schemas for an index; trying until they agree"
            );
        }
        tokio::select! {
            () = tokio::time::sleep(wait) => wait = (wait * 2).min(RECONCILE_RETRY_MAX),
            Ok(()) = meetings.changed() => wait = RECONCILE_RETRY_FIRST,
        }
    }
}

/// One round, or why it could not finish.
async fn reconcile_once(
    coordinator: &ActorRef<super::ClusterCoordinator>,
    index: &str,
) -> Result<Round, String> {
    let targets = coordinator
        .ask(super::GetDeleteTargets)
        .await
        .map_err(|e| format!("the cluster coordinator did not answer: {e}"))?;
    let status = coordinator.ask(super::GetStatus).await.ok();
    let reach = match reach_to_change(&targets, status.as_ref(), index) {
        Ok(reach) => reach,
        Err(OrchestratorError::PeerUnreachable { .. }) => return Ok(Round::Apart),
        Err(err) => return Err(err.to_string()),
    };
    // Read every node's schema first, holding nothing. When they all agree — the round another
    // node started already ran, or nothing was missing — there is nothing to do. Otherwise the
    // edit starts from the schema they would merge to, so the first round normally finishes.
    let held_op = ClientOp::GetRawSchema {
        index: index.to_string(),
        minting_by: None,
    };
    let mut answers = Vec::new();
    for (node, answer) in reach.ask_all(&held_op).await {
        let value = answer.map_err(|e| e.to_string())?;
        if !value.is_null() {
            let schema = decode::<IndexSchema>(&node, value).map_err(|e| e.to_string())?;
            answers.push((node, schema));
        }
    }
    // A node down for a drop the others recorded drops now; agreeing on its schema instead
    // would bring the dropped index back on every node.
    let counted = count_drops(answers, 0);
    if !counted.missed.is_empty() {
        reach
            .finish_missed_drops(index, counted.dropped_at, &counted.missed)
            .await
            .map_err(|e| e.to_string())?;
    }
    let held: Vec<IndexSchema> = counted
        .standing
        .into_iter()
        .map(|(_, schema)| schema)
        .collect();
    let Some(base) = merged_view(held.iter()) else {
        return Ok(Round::Alike);
    };
    let fingerprint = base.calculate_fingerprint();
    let agreed = held.len() == reach.nodes.len()
        && held.iter().all(|schema| {
            schema.version == base.version && schema.calculate_fingerprint() == fingerprint
        });
    if agreed {
        return Ok(Round::Alike);
    }
    let unchanged = FieldEdit {
        field_updates: BTreeMap::new(),
        default_fields: None,
    };
    match run_edit(&reach, index, base, Edit::Fields(&unchanged))
        .await
        .map_err(|e| e.to_string())?
    {
        EditOutcome::Done { version, .. } => Ok(Round::Agreed(version)),
        EditOutcome::Refused(body) => Err(body["reason"].as_str().unwrap_or("refused").to_string()),
    }
}

/// Where a node's schema records are behind another's: drops it missed, as `(index, dropped_at)`,
/// and indexes whose live schemas differ.
#[derive(Debug, Default, PartialEq, Eq)]
struct Behind {
    finish: Vec<(String, u64)>,
    reconcile: Vec<String>,
}

/// What one node's schema records need, compared with another's.
fn compare_records(held: &[SchemaRecord], other: &[SchemaRecord]) -> Behind {
    let mut verdict = Behind::default();
    for mine in held.iter().filter(|record| !record.records_drop()) {
        let theirs = count_drops(
            other
                .iter()
                .filter(|record| record.index == mine.index)
                .map(|record| ((), record)),
            0,
        );
        if mine.dropped_by(theirs.dropped_at) {
            verdict.finish.push((mine.index.clone(), theirs.dropped_at));
        } else if theirs.standing.iter().any(|(_, record)| {
            !record.records_drop()
                && (record.version, record.thumbprint) != (mine.version, mine.thumbprint)
        }) {
            verdict.reconcile.push(mine.index.clone());
        }
    }
    verdict
}

/// Compare this node's schema records with `peer`'s and set both right: a drop one of them missed
/// is finished on it, and an index whose live schemas differ is handed to this node's reconcile.
/// An index only one of them holds is left to the next lookup of it.
pub(super) async fn exchange_schemas(
    coordinator: &kameo::actor::ActorRef<super::ClusterCoordinator>,
    peer: Uuid,
) -> Result<(), String> {
    let targets = coordinator
        .ask(super::GetDeleteTargets)
        .await
        .map_err(|err| err.to_string())?;
    let here = Node::Local(
        targets
            .local_orchestrator
            .ok_or("this node's orchestrator is not up yet")?,
    );
    let there = Node::Peer(peer);
    let reach = Reach {
        nodes: Vec::new(),
        pool: targets.pool,
        links: targets.links,
    };
    let records = async |node: &Node| {
        let value = reach.ask(node, ClientOp::SchemaRecords).await?;
        decode::<Vec<SchemaRecord>>(node, value)
    };
    let theirs = match records(&there).await {
        Ok(records) => records,
        Err(err) if unknown_there(&err) => return Ok(()),
        Err(err) => return Err(err.to_string()),
    };
    let mine = records(&here).await.map_err(|err| err.to_string())?;

    let behind_here = compare_records(&mine, &theirs);
    let behind_there = compare_records(&theirs, &mine);
    let mut unfinished = Vec::new();
    for (node, missed) in [(&here, behind_here.finish), (&there, behind_there.finish)] {
        for (index, dropped_at) in missed {
            let op = ClientOp::FinishDrop {
                index: index.clone(),
                dropped_at,
            };
            if let Err(err) = reach.ask(node, op).await {
                unfinished.push(format!(
                    "the drop of index '{index}' is not finished on {}: {err}",
                    node.name()
                ));
            }
        }
    }
    // Asked for here, and by the peer's own exchange there: a round covers every node, and the
    // reconcile ends only when they agree.
    for index in behind_here.reconcile {
        let op = ClientOp::ReconcileSchema {
            index: index.clone(),
        };
        if let Err(err) = reach.ask(&here, op).await {
            unfinished.push(format!(
                "the schemas of index '{index}' differ, and were not reconciled: {err}"
            ));
        }
    }
    if unfinished.is_empty() {
        Ok(())
    } else {
        Err(unfinished.join("; "))
    }
}

/// Whether a peer answered that it knows no such operation: it runs a build from before it, and
/// has nothing to exchange until it is upgraded and connects again.
pub(super) fn unknown_there(err: &OrchestratorError) -> bool {
    err.to_string().contains("unknown variant")
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::{FieldDef, TantivyFieldType};

    fn schema(fields: Vec<FieldDef>) -> IndexSchema {
        let mut schema = IndexSchema::default();
        for field in fields {
            schema.fields.insert(field.name.clone(), field);
        }
        schema
    }

    /// What a node learned from writes is carried into a schema that lacks it, widened where
    /// both hold it; a declared field the schema lacks was removed, and stays removed.
    #[test]
    fn only_learned_fields_are_merged_in() {
        let mut into = schema(vec![
            FieldDef::new("title".to_string(), TantivyFieldType::Text),
            FieldDef::new_learned("level".to_string(), TantivyFieldType::I64),
        ]);
        let from = schema(vec![
            FieldDef::new("removed".to_string(), TantivyFieldType::Text),
            FieldDef::new_learned("reading".to_string(), TantivyFieldType::F64),
            FieldDef::new_learned("level".to_string(), TantivyFieldType::Text),
        ]);
        assert!(merge_learned(&mut into, &from));
        assert!(!into.fields.contains_key("removed"));
        assert_eq!(
            into.fields["reading"].field_type,
            TantivyFieldType::F64,
            "a learned field it lacked"
        );
        assert_eq!(into.fields["level"].field_type, TantivyFieldType::Text);
        assert!(!merge_learned(&mut into, &from), "nothing more to bring");
    }

    /// An owner change moves `tenant` alone: made once, it leaves the schema as it is when made
    /// again, and an index another tenant owns is refused both ways.
    #[test]
    fn an_owner_change_moves_the_owner_alone() {
        let owned_by = |tenant: Option<&str>| {
            let mut held = schema(vec![FieldDef::new(
                "title".to_string(),
                TantivyFieldType::Text,
            )]);
            held.tenant = tenant.map(str::to_string);
            held.version = 7;
            held
        };
        let after = |change: OwnerChange, held: &IndexSchema| match change.apply(held) {
            Edited::Proposal(next, _) => {
                assert_eq!(next.calculate_fingerprint(), held.calculate_fingerprint());
                assert_eq!(next.version, held.version, "the round sets the version");
                Ok(next.tenant)
            }
            Edited::Refused(reason) => Err(reason),
            Edited::Unknown(_) => panic!("an owner change names no field"),
        };
        let adopt = || OwnerChange::Adopt("acme".to_string());
        let release = || OwnerChange::Release("acme".to_string());

        assert_eq!(after(adopt(), &owned_by(None)), Ok(Some("acme".into())));
        assert_eq!(
            after(adopt(), &owned_by(Some("acme"))),
            Ok(Some("acme".into()))
        );
        assert_eq!(after(release(), &owned_by(Some("acme"))), Ok(None));
        assert_eq!(after(release(), &owned_by(None)), Ok(None));
        let refused = after(adopt(), &owned_by(Some("globex"))).unwrap_err();
        assert!(
            refused.contains("release it from 'globex' first"),
            "{refused}"
        );
        let refused = after(release(), &owned_by(Some("globex"))).unwrap_err();
        assert!(
            refused.contains("owned by tenant 'globex', not 'acme'"),
            "{refused}"
        );
    }

    /// Marking a learned field indexed pins it: it is declared from then on, so switching it off
    /// again does not let it widen over the column built for it.
    #[test]
    fn promoting_a_learned_field_makes_it_declared() {
        let held = schema(vec![FieldDef::new_learned(
            "level".to_string(),
            TantivyFieldType::I64,
        )]);
        let edit = FieldEdit {
            field_updates: BTreeMap::from([("level".to_string(), true)]),
            default_fields: None,
        };
        let Ok(Edited::Proposal(next, outcome)) = edit.apply(&held) else {
            panic!("a known field is edited");
        };
        assert_eq!(outcome.applied, vec!["level".to_string()]);
        assert!(next.fields["level"].indexed);
        assert!(!next.fields["level"].learned);
    }

    /// A peer's refusal arrives as `Remote`, whatever it raised, and is still the caller's
    /// answer; a peer that could not answer, or answered in a form this node cannot read, is not.
    #[test]
    fn a_peer_refusal_is_read_by_its_verdict() {
        let from_peer = |verdict| OrchestratorError::Remote {
            verdict,
            message: "tokenizer 'hr_stem' is not known to this node".to_string(),
        };
        assert!(refuses_the_change(&from_peer(RemoteVerdict::BadRequest)));
        assert!(refuses_the_change(&from_peer(RemoteVerdict::QuotaExceeded)));
        assert!(refuses_the_change(&OrchestratorError::Validation(
            "a local refusal".to_string()
        )));
        assert!(!refuses_the_change(&from_peer(RemoteVerdict::Unavailable)));
        assert!(!refuses_the_change(&from_peer(RemoteVerdict::ServerFault)));
        assert!(!refuses_the_change(&OrchestratorError::PeerUnreachable {
            message: "older build".to_string()
        }));
    }

    /// Rounds that come to `outcomes` in turn, and agree after them: how many were run, whether
    /// the reconcile is over, and what tells it of a peer met.
    struct Rounds {
        run: Arc<std::sync::atomic::AtomicUsize>,
        over: tokio::task::JoinHandle<()>,
        meetings: watch::Sender<u64>,
    }

    impl Rounds {
        fn of(outcomes: &'static [Result<Round, &'static str>]) -> Self {
            let run = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let meetings = watch::Sender::new(0);
            let over = tokio::spawn({
                let (run, met) = (run.clone(), meetings.subscribe());
                async move {
                    let round = || {
                        let turn = run.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let outcome = outcomes.get(turn).copied().unwrap_or(Ok(Round::Agreed(2)));
                        async move { outcome.map_err(str::to_string) }
                    };
                    until_agreed("books", met, round).await;
                }
            });
            Self {
                run,
                over,
                meetings,
            }
        }

        async fn run_within(&self, wait: Duration) -> usize {
            tokio::time::sleep(wait).await;
            self.run.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn agreed(self) -> usize {
            let over = tokio::time::timeout(Duration::from_secs(5), self.over);
            over.await.expect("still not agreed").unwrap();
            self.run.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// A round that fails is followed by another until the nodes agree.
    #[tokio::test]
    async fn a_reconcile_ends_when_the_nodes_agree() {
        let rounds = Rounds::of(&[Err("no answer")]);
        assert_eq!(rounds.agreed().await, 2);
    }

    /// With a member away there is no round to run, however long that lasts: the next one is run
    /// when a peer connects.
    #[tokio::test]
    async fn a_reconcile_waits_for_a_member_that_is_away() {
        let rounds = Rounds::of(&[Ok(Round::Apart)]);
        assert_eq!(rounds.run_within(RECONCILE_RETRY_FIRST * 2).await, 1);
        rounds.meetings.send_modify(|met| *met += 1);
        assert_eq!(rounds.agreed().await, 2);
    }

    /// A peer that connects while a failure is waited out ends the wait: it may be the one that
    /// the round failed on.
    #[tokio::test]
    async fn a_peer_met_ends_the_wait_after_a_failure() {
        let rounds = Rounds::of(&[Err("no answer")]);
        assert_eq!(rounds.run_within(RECONCILE_SETTLE * 2).await, 1);
        rounds.meetings.send_modify(|met| *met += 1);
        assert_eq!(rounds.run_within(RECONCILE_SETTLE * 2).await, 2);
    }

    /// Two nodes' records, compared from either side: a live schema at or below the other's drop
    /// is a drop that node missed, live schemas that differ are reconciled, and an index only
    /// one of them holds is left to the next lookup.
    #[test]
    fn an_exchange_finishes_missed_drops_on_both_ends_and_reconciles_differences() {
        let record = |index: &str, version, dropped, thumbprint| SchemaRecord {
            index: index.to_string(),
            version,
            dropped,
            thumbprint,
        };
        let local = vec![
            record("dropped_meanwhile", 2, false, 7),
            record("agreed", 5, false, 1),
            record("differs", 5, false, 1),
            record("minted_above", 6, false, 9),
            record("dropped_here", 4, true, 0),
        ];
        let peer = vec![
            record("dropped_meanwhile", 3, true, 0),
            record("agreed", 5, false, 1),
            record("differs", 5, false, 2),
            record("minted_above", 5, true, 0),
            record("dropped_here", 3, false, 1),
            record("only_there", 1, false, 1),
        ];
        assert_eq!(
            compare_records(&local, &peer),
            Behind {
                finish: vec![("dropped_meanwhile".to_string(), 3)],
                reconcile: vec!["differs".to_string()],
            }
        );
        assert_eq!(
            compare_records(&peer, &local),
            Behind {
                finish: vec![("dropped_here".to_string(), 4)],
                reconcile: vec!["differs".to_string()],
            }
        );
    }
}
