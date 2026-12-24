//! Read-side machinery: merge primitives, sort keys, projection, document validation,
//! and the reason accounting every search or fan-out response is assembled from.

use super::*;

use futures::stream::StreamExt;
use std::collections::{HashMap, HashSet};

use anyhow::Result;
use tracing::warn;
use uuid::Uuid;

// Re-export SortSpec and SortOrder from storage crate
use serde_json::Value as JsonValue;
use storage::{FieldDef, IndexSchema, TantivyFieldType};
pub use storage::{SortOrder, SortSpec};
// The projection itself lives in storage now — a shard applies it to each hit before the
// wire, and the merge applies it again after. One function serves both so the two cannot
// drift; the re-export keeps every caller here spelling it the way they did.
pub(super) use storage::apply_field_projection;

/// The prefix a per-document reason carries: its place in the batch it was sent in.
pub(super) const DOCUMENT_PREFIX: &str = "document ";

/// Split `document 7: reason` into its position and its reason, if that is what it is.
pub(super) fn split_document_reason(error: &str) -> Option<(usize, &str)> {
    let rest = error.strip_prefix(DOCUMENT_PREFIX)?;
    let (position, reason) = rest.split_once(": ")?;
    Some((position.parse().ok()?, reason))
}

/// Restate reasons numbered against one batch in the numbering its caller used.
///
/// Whoever answered a batch numbered its reasons against the batch *it* received, which is not
/// the numbering the caller counts in: a peer answers about the slice forwarded to it, and a
/// micro-batch of an NDJSON stream answers about five hundred documents out of a file. A
/// position from the wrong numbering is worse than none, because it names a real item that is
/// fine.
///
/// Exactly `unwritten` reasons come back, which is what makes the answer addable — written plus
/// reasons is what was received. Reasons that name no item are attached to items they cost
/// rather than reported beside them, and a shortfall nobody explained is stated by
/// `unattributed` rather than left for the caller to find by subtracting.
///
/// The opposite imbalance — more reasons than items unwritten — cannot come from a peer running
/// this code, and the surplus is folded into the last reason rather than dropped. The count has
/// to hold for the answer to add up, but a reason someone took the trouble to send is the only
/// account of a failure that exists, and silently discarding it is how a real cause disappears.
pub(crate) fn renumber_reasons(
    reasons: &[String],
    positions: &[usize],
    label: &str,
    unwritten: usize,
    attribution: &str,
    unaccounted: impl Fn() -> String,
) -> Vec<String> {
    balance_reasons(
        reasons,
        unwritten,
        |reason| match split_document_reason(reason) {
            Some((theirs, why)) if theirs < positions.len() => {
                format!("{label} {}: {why}", positions[theirs])
            }
            // Not about one item, or numbered against a batch this is not: kept as what was
            // said, against an item it cost.
            _ => format!("{attribution}: {reason}"),
        },
        attribution,
        unaccounted,
    )
}

/// Exactly one reason per item that was not accounted for, whatever the reasons arrived as.
///
/// The counting half of [`renumber_reasons`], separated because there are two ways to name the
/// item a reason is about and only one way to make the count add up. A bulk write names
/// positions in the caller's batch; a bulk delete names ids, which mean the same thing on every
/// node and so need no renumbering at all. `restate` is the difference between them.
///
/// Two imbalances, both handled rather than trusted: too few reasons is padded with
/// `unexplained`, because a shortfall a caller has to find by subtracting is not an answer; too
/// many is folded onto the last reason, because a reason someone took the trouble to send is the
/// only account of a failure that exists.
pub(super) fn balance_reasons(
    reasons: &[String],
    unaccounted: usize,
    restate: impl Fn(&str) -> String,
    attribution: &str,
    unexplained: impl Fn() -> String,
) -> Vec<String> {
    let mut balanced: Vec<String> = Vec::with_capacity(unaccounted);
    let mut surplus: Vec<&str> = Vec::new();

    for reason in reasons {
        if balanced.len() == unaccounted {
            surplus.push(reason.as_str());
            continue;
        }
        balanced.push(restate(reason));
    }

    while balanced.len() < unaccounted {
        balanced.push(unexplained());
    }

    // More was said than there are items to say it against. Carried on the last reason so the
    // count still adds up and nothing said is lost.
    if !surplus.is_empty()
        && let Some(last) = balanced.last_mut()
    {
        last.push_str(&format!(
            " ({attribution} also reported: {})",
            surplus.join("; ")
        ));
    }

    balanced
}

/// What a peer's answer means for the documents this node forwarded to it.
///
/// One reason per document the peer did not write, which is what keeps the coordinating node's
/// own answer addable: `items_written` plus `errors` is `items_received`, on one node or five.
///
/// A peer numbers its reasons against the batch *it* received, so each is renumbered to the
/// position the caller used — a position from someone else's batch is worse than none, because
/// it names a real document that is fine. A reason in any other shape is about the request
/// rather than one document, so it is attached to the documents it cost rather than reported
/// beside them.
///
/// The last case is a peer whose numbers do not add up: fewer reasons than documents it failed
/// to write. It cannot happen between two nodes running this code, and it is stated rather than
/// left as a silent shortfall when it does, because a caller cannot act on a gap it has to infer
/// by subtracting.
pub(super) fn remote_rejections(
    node_id: Uuid,
    positions: &[usize],
    written: usize,
    reasons: &[String],
) -> Vec<String> {
    renumber_reasons(
        reasons,
        positions,
        "document",
        positions.len().saturating_sub(written),
        &format!("node {node_id}"),
        || {
            format!(
                "a document forwarded to node {node_id} was neither written nor refused: it \
                 reported {written} written of {} with {} reasons",
                positions.len(),
                reasons.len()
            )
        },
    )
}

/// What a peer's answer means for the ids this node forwarded to it, on a bulk delete.
///
/// The delete counterpart of [`remote_rejections`], and simpler for one reason: a delete's
/// reasons name ids, and an id means the same thing on every node. A position does not, which is
/// the whole reason the write path renumbers — so there is nothing to renumber here, and a reason
/// already about one of the forwarded ids is passed through as the peer said it.
///
/// A reason in any other shape is about the request rather than one id — "the shard did not take
/// the batch", say — so it is attributed to the node that said it and attached to an id it cost.
/// Which node matters there, and does not for an id-shaped reason: the caller's own local
/// failures read `{id}: why` too, and one flat list keyed by id is the answer, whichever node
/// handled the id.
pub(super) fn remote_delete_rejections(
    node_id: Uuid,
    ids: &[String],
    deleted: usize,
    reasons: &[String],
) -> Vec<String> {
    let forwarded: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let attribution = format!("node {node_id}");
    balance_reasons(
        reasons,
        ids.len().saturating_sub(deleted),
        |reason| match reason.split_once(": ") {
            Some((id, _)) if forwarded.contains(id) => reason.to_string(),
            _ => format!("{attribution}: {reason}"),
        },
        &attribution,
        || {
            format!(
                "an id forwarded to node {node_id} was neither deleted nor refused: it reported \
                 {deleted} deleted of {} with {} reasons",
                ids.len(),
                reasons.len()
            )
        },
    )
}

/// The borrowed pieces a scatter-gather search reads, whichever lane serves it: the actor's
/// own shard map or the engine's `ArcSwap` snapshot of the same map, the schema `load_schema`
/// resolved, and the fan-out bound both lanes carry. The gather body is written once against
/// this so the two paths cannot drift — same per-shard window, same failure accounting, same
/// merge order, same refusal sequence.
pub(super) struct ScatterCtx<'a> {
    pub(super) shards: &'a HashMap<Uuid, MicroshardActor>,
    pub(super) schema: &'a IndexSchema,
    pub(super) max_concurrent_shard_searches: usize,
}

impl ScatterCtx<'_> {
    /// Ask every shard for the whole window from the front — any of them may hold all of it —
    /// then merge the pages under the requested order and answer the caller's slice.
    ///
    /// `arrays` rides the fetch phase to the shards that own the page, so an array is
    /// shortened where the document is built rather than after it has crossed to this node —
    /// and led by its matching elements there, where the whole array still is.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn gather(
        &self,
        index: &str,
        query: &str,
        window: SearchWindow,
        fields: Option<&[String]>,
        sort: Option<&SortSpec>,
        arrays: ArrayCut,
        metrics: Option<&storage::MetricsSpec>,
        grep: Option<&storage::grep::GrepSpec>,
    ) -> Result<JsonValue, OrchestratorError> {
        let start = std::time::Instant::now();
        let schema = self.schema;

        // An index this node holds no schema for — never created, or dropped — is not one that
        // matched nothing. Answered empty, a misspelled name read as a query with no hits, and
        // the stats said every shard had answered.
        if holds_no_index(schema) {
            return Err(OrchestratorError::Storage(StoreError::IndexNotFound(
                index.to_string(),
            )));
        }

        // The identifier travels under the shadow name on the way out, so the projection is
        // rewritten before it is checked or applied.
        let fields = fields.map(|list| normalize_projection_fields(schema, list));
        let fields = fields.as_deref();

        // Refuse a sort the index cannot answer before asking any shard: every shard would
        // fail the same way, and a scatter-gather reports that as a partial failure inside a
        // 200 rather than as the bad request it is.
        if let Some(refusal) = unsortable_sort_field(schema, sort) {
            return Err(refusal);
        }
        // The same for a min or max: a field with no column, or a type with no order, would fail on
        // every shard alike.
        if let Some(refusal) = unmeasurable_metric_field(schema, metrics) {
            return Err(refusal);
        }
        // And for a grep: a pattern that does not compile, or a field with no trigram column.
        if let Some(spec) = grep {
            storage::grep::compile(spec)
                .and_then(|_| storage::grep::trigram_column(schema, &spec.field))
                .map_err(OrchestratorError::Storage)?;
        }

        // The search runs in two phases: every shard answers keys only — score, sort
        // key and document id — the merge windows those, and phase two asks the owning
        // shards for just the documents that survived. A `shards × limit` fan-out used
        // to carry `shards × limit` full documents across the wire so that all but a
        // `limit` of them could be discarded here.
        let shard_targets: Vec<(Uuid, MicroshardActor)> = self
            .shards
            .iter()
            .map(|(&shard_id, shard)| (shard_id, shard.clone()))
            .collect();
        let shard_results: Vec<_> =
            futures::stream::iter(shard_targets.into_iter().map(|(shard_id, shard)| {
                // Every shard is asked for the whole window from the front, because any of
                // them may hold all of it. The skip is applied once, below.
                let req = SearchKeysRequest {
                    index: index.to_string(),
                    query: query.to_string(),
                    limit: Some(window.fetch_count()),
                    sort: sort.cloned(),
                    metrics: metrics.cloned(),
                    grep: grep.cloned(),
                };
                async move { (shard_id, shard.handle_search_keys(req).await) }
            }))
            .buffer_unordered(self.max_concurrent_shard_searches.max(1))
            .collect()
            .await;

        // Each shard's hits stay contiguous, so a hit's place inside its shard's block
        // is its rank there — the position the merge's tie-break reads.
        let mut key_hits: Vec<(Uuid, usize, storage::KeyHit)> = Vec::new();
        // Kept as values rather than formatted here: whether nothing ran at all, and whose fault
        // that was, is decided from the errors themselves once the gather is complete.
        let mut failures: Vec<(Uuid, OrchestratorError)> = Vec::new();
        let mut shard_success = 0usize;
        let mut total_hits_sum = 0usize;
        // Every shard parses the same query string, so collect the distinct set.
        let mut discarded: Vec<String> = Vec::new();
        // Every shard runs the same sort against the same schema, so one shard reporting an
        // approximate order describes the whole answer. A shard with no built index reports
        // nothing, hence first-wins rather than agreement.
        let mut approximate_sort: Option<String> = None;
        // Every shard runs the node's one policy against the same schema, so one shard's account
        // of the default fields is the index's. First-wins, as for `approximate_sort`.
        let mut narrowed_default_fields: Option<storage::NarrowedDefaultFields> = None;
        // One shard is enough. Shards can hold different schemas for the same index, and a
        // query that one of them could not run at all is not answered by the ones that could.
        let mut emptied = false;
        // The shards ran in parallel, so the stage cost of the search is the worst of
        // them, not the sum. Fetch and build fold in here too: the approximate-sort path
        // fetches its candidate documents inside the key phase.
        // The lowest of the shards' lows and the highest of their highs; a shard that matched
        // nothing has no value and changes neither. A failed shard is in `failed` and `errors`,
        // so a metric over fewer shards than the index has is never silently narrowed.
        let mut merged_metrics: Option<storage::FieldMetrics> =
            metrics.map(storage::FieldMetrics::nothing);
        // The shards' grep reports, summed: a partial shard makes the answer partial.
        let mut grep_report: Option<storage::grep::GrepReport> =
            grep.map(|_| storage::grep::GrepReport::default());
        let mut timings = storage::SearchTimings::default();
        for (shard_id, result) in shard_results {
            match result {
                Ok(r) => {
                    if let (Some(into), Some(from)) = (grep_report.as_mut(), r.grep.as_ref()) {
                        into.merge(from);
                    }
                    if let (Some(into), Some(from)) = (merged_metrics.as_mut(), r.metrics.as_ref())
                    {
                        into.merge(from);
                    }
                    emptied |= r.emptied;
                    total_hits_sum += r.total_hits;
                    timings.parse_ms = timings.parse_ms.max(r.timings.parse_ms);
                    timings.walk_ms = timings.walk_ms.max(r.timings.walk_ms);
                    timings.resolve_ms = timings.resolve_ms.max(r.timings.resolve_ms);
                    timings.fetch_ms = timings.fetch_ms.max(r.timings.fetch_ms);
                    timings.build_ms = timings.build_ms.max(r.timings.build_ms);
                    for (pos, hit) in r.hits.into_iter().enumerate() {
                        key_hits.push((shard_id, pos, hit));
                    }
                    for note in r.discarded {
                        if !discarded.contains(&note) {
                            discarded.push(note);
                        }
                    }
                    approximate_sort = approximate_sort.or(r.approximate_sort);
                    narrowed_default_fields = narrowed_default_fields.or(r.narrowed_default_fields);
                    shard_success += 1;
                }
                Err(err) => {
                    warn!(%shard_id, error = %err, "Scatter search shard failed");
                    failures.push((shard_id, err));
                }
            }
        }

        // Every shard ran the same query under the same budget, so a deadline that fired on
        // one of them describes the whole search: the shards that finished are a page of a
        // search that did not complete, not an answer. Refused whole — the same call the
        // `emptied` path below makes, and for the same reason: a partial 200 is
        // indistinguishable from the query having meant something it did not.
        for (_, err) in &failures {
            if let OrchestratorError::SearchDeadlineExceeded {
                elapsed_ms,
                budget_ms,
            } = err
            {
                return Err(OrchestratorError::SearchDeadlineExceeded {
                    elapsed_ms: *elapsed_ms,
                    budget_ms: *budget_ms,
                });
            }
        }

        // Nothing ran, so there is nothing to qualify: refuse rather than answer with the empty
        // page a partial outage would produce. This is where the one refusal the sort guard above
        // cannot make lands — `fast` is a declaration and the column is written from it when the
        // index is built, so a field declared fast after the fact has no column to order by, and
        // only the built index knows that.
        if let Some(refusal) = no_shard_answered(index, shard_success, &failures) {
            return Err(refusal);
        }

        // Refuse instead of answering — and before phase two spends a fetch on a query
        // that ran as nothing. The zero it produces is not a negative result; reported
        // as a 200 it cannot be told apart from "no document matches", which is the same
        // confusion an unrunnable sort caused.
        if emptied {
            return Err(OrchestratorError::UnrunnableQuery {
                notes: discarded.join("; "),
            });
        }

        // The node's own work in both phases is accounted as `merge`: ordering the keys,
        // grouping the window by shard, and assembling the page.
        let mut merge_ms = 0u64;
        let merge_start = std::time::Instant::now();
        order_key_hits(&mut key_hits, sort);
        let windowed: Vec<(Uuid, usize, storage::KeyHit)> = window.apply(key_hits);
        let fetch_groups = group_window_by_shard(&windowed);
        merge_ms += merge_start.elapsed().as_millis() as u64;

        // Phase two: only the documents the window kept, and only from the shards that
        // own them. `fields` is the caller's projection as the caller spelled it — the
        // merge's own needs no longer ride inside the document, because the sort key
        // travels beside the `KeyHit` that asked for this fetch.
        let fetch_results: Vec<_> =
            futures::stream::iter(fetch_groups.into_iter().map(|(shard_id, ids)| {
                let req = FetchDocsRequest {
                    index: index.to_string(),
                    ids,
                    fields: fields.map(|list| list.to_vec()),
                    array_limit: arrays.limit,
                    match_query: arrays.lead_with_matches.then(|| query.to_string()),
                    grep: grep.cloned(),
                };
                let shard = self.shards[&shard_id].clone();
                async move { (shard_id, shard.handle_fetch_docs(req).await) }
            }))
            .buffer_unordered(self.max_concurrent_shard_searches.max(1))
            .collect()
            .await;

        let mut docs: HashMap<(Uuid, String), JsonValue> = HashMap::new();
        for (shard_id, result) in fetch_results {
            match result {
                Ok(reply) => {
                    timings.fetch_ms = timings.fetch_ms.max(reply.fetch_ms);
                    timings.build_ms = timings.build_ms.max(reply.build_ms);
                    timings.fetched_docs += reply.docs.len();
                    for (id, doc) in reply.docs {
                        docs.insert((shard_id, id), doc);
                    }
                }
                Err(err) => {
                    // A shard that failed here cost the window its documents, not the
                    // search its answer: the hits it owned are dropped below, and the
                    // failure joins `errors` the way a phase-one failure would. A
                    // deadline is different — same search, same budget, same refusal.
                    warn!(%shard_id, error = %err, "Document fetch shard failed");
                    failures.push((shard_id, err));
                }
            }
        }
        for (_, err) in &failures {
            if let OrchestratorError::SearchDeadlineExceeded {
                elapsed_ms,
                budget_ms,
            } = err
            {
                return Err(OrchestratorError::SearchDeadlineExceeded {
                    elapsed_ms: *elapsed_ms,
                    budget_ms: *budget_ms,
                });
            }
        }
        let errors = shard_error_notes(&failures);

        let assembly_start = std::time::Instant::now();
        let hits: Vec<JsonValue> = windowed
            .into_iter()
            .filter_map(|(shard_id, _pos, key)| {
                let storage::KeyHit {
                    score,
                    id,
                    sort_key,
                } = key;
                // Absent means the document is gone — deleted between the phases, or on
                // a shard that failed its fetch. Skipping it is what the doc-map lookup
                // always did; a missing row is not a hole in the page worth an error.
                let mut doc = docs.remove(&(shard_id, id))?;
                if let JsonValue::Object(ref mut o) = doc {
                    o.insert(
                        "_score".to_string(),
                        serde_json::Number::from_f64(score as f64)
                            .map(JsonValue::Number)
                            .unwrap_or(JsonValue::Null),
                    );
                    // Stamped for the merge above this one: `SORT_KEY_FIELD` survives
                    // the projection below and lets a cross-node merge re-order these
                    // hits even when the sort field was projected away.
                    if sort.is_some()
                        && let Some(sort_key) = &sort_key
                    {
                        o.insert(SORT_KEY_FIELD.to_string(), sort_key.to_json());
                    }
                }
                // Apply field projection if specified
                Some(match fields {
                    Some(field_list) => apply_field_projection(doc, field_list),
                    None => doc,
                })
            })
            .collect();
        merge_ms += assembly_start.elapsed().as_millis() as u64;

        let mut response = serde_json::json!({
            "hits": hits,
            "hits_returned": hits.len(),
            "total_hits": total_hits_sum,
            "limit": window.limit,
            "offset": window.offset,
            "took_ms": start.elapsed().as_millis(),
            "stats": {
                "shards": {
                    "total": self.shards.len(),
                    "responded": shard_success,
                    "failed": errors.len()
                },
                // The schema these shards were searched under, so a merge across nodes can tell
                // whether they all searched the same one.
                "schema": searched_schema_stats(schema),
                // Per-stage the worst shard — they ran in parallel — plus this node's
                // own merge, and the rows the shards fetched between them.
                "timings_ms": {
                    "parse": timings.parse_ms,
                    "walk": timings.walk_ms,
                    "resolve": timings.resolve_ms,
                    "fetch": timings.fetch_ms,
                    "build": timings.build_ms,
                    "merge": merge_ms,
                },
                "fetched_docs": timings.fetched_docs,
            },
        });
        attach_shard_errors(&mut response, errors);
        discarded.extend(unknown_projection_fields(schema, fields));
        attach_discarded(&mut response, discarded);
        attach_approximate_sort(&mut response, approximate_sort);
        attach_narrowed_default_fields(&mut response, narrowed_default_fields);
        if let Some(merged) = merged_metrics {
            response["metrics"] = merged.to_json();
        }
        if let Some(report) = grep_report {
            response["grep"] = serde_json::to_value(report).unwrap_or_default();
        }
        Ok(response)
    }
}

/// Order the key phase's hits into one sequence, deterministically.
///
/// The primary key is the caller's sort — the normalized [`storage::SortKey`] each hit
/// carries, compared by the same rules [`compare_hits_by_field`] orders stamped values
/// — or the relevance score descending when no sort was requested. Neither key is a
/// total order: every document matching one term scores identically, and a sort field
/// repeats as readily as any other value. So a tie falls to the shard's id — fixed when
/// the shard was created — and then to the hit's place in that shard's own ordering,
/// which the engine has already made total. That is the same tie-break
/// `order_hit_blocks` gives a cross-node merge, so a page means the same thing here.
pub(super) fn order_key_hits(hits: &mut [(Uuid, usize, storage::KeyHit)], sort: Option<&SortSpec>) {
    hits.sort_by(
        |(left_shard, left_pos, left), (right_shard, right_pos, right)| {
            let primary = match sort {
                Some(spec) => {
                    let left_key = left.sort_key.as_ref().map(storage::SortKey::to_json);
                    let right_key = right.sort_key.as_ref().map(storage::SortKey::to_json);
                    compare_sort_values(left_key.as_ref(), right_key.as_ref(), spec.order)
                }
                None => right
                    .score
                    .partial_cmp(&left.score)
                    .unwrap_or(std::cmp::Ordering::Equal),
            };
            primary
                .then_with(|| left_shard.cmp(right_shard))
                .then_with(|| left_pos.cmp(right_pos))
        },
    );
}

/// Group a windowed, ordered page of keys into one fetch request per owning shard.
///
/// The ids inside each shard's request keep their window order, which is the order
/// [`storage::HybridStore::fetch_documents`] answers in — the assembly reads a lookup,
/// not a re-sort.
pub(super) fn group_window_by_shard(
    window: &[(Uuid, usize, storage::KeyHit)],
) -> Vec<(Uuid, Vec<String>)> {
    let mut groups: Vec<(Uuid, Vec<String>)> = Vec::new();
    for (shard_id, _, hit) in window {
        match groups.iter_mut().find(|(id, _)| id == shard_id) {
            Some((_, ids)) => ids.push(hit.id.clone()),
            None => groups.push((*shard_id, vec![hit.id.clone()])),
        }
    }
    groups
}

pub(super) fn hit_score(hit: &JsonValue) -> f64 {
    hit.get("_score").and_then(|s| s.as_f64()).unwrap_or(0.0)
}

/// Metadata field carrying the normalized sort value of a hit.
///
/// Injected by the shard-gather search paths (`engine_search` / `orch_search`) before
/// field projection runs, and consumed by every merge layer. Because it is `_`-prefixed
/// it survives `apply_field_projection` automatically, so cross-node merges can order
/// results even when the user's `return` projection excludes the sort field itself. It
/// is stripped from every hit at the client boundary (`route_and_handle`).
pub(super) const SORT_KEY_FIELD: &str = "_sort_key";

/// The refusal a scatter-gather owes its caller when not one shard could run the query.
///
/// A failed shard alongside a successful one is a partial answer, and reporting it as hits plus
/// `errors` is right: some of the data was read. With no successful shard there is no answer to
/// qualify — only a `200` whose empty `hits` array is indistinguishable from a search that ran
/// everywhere and matched nothing, with the reason in a key most callers never read.
///
/// The reasons are deduplicated and the shard ids dropped: every shard runs the same query
/// against the same schema, so they fail the same way, and repeating one reason per shard reads
/// as several different problems.
pub(super) fn no_shard_answered(
    index: &str,
    shard_success: usize,
    failures: &[(Uuid, OrchestratorError)],
) -> Option<OrchestratorError> {
    if shard_success > 0 || failures.is_empty() {
        return None;
    }

    // Every shard was shed — refused before it started, because the request's budget was spent
    // waiting for a read thread. Nothing about the request or the data is wrong: the node was
    // behind. So the answer is the shed itself, the `503` every other shed op answers, which
    // `ShedLog` counts rather than logging. Folded into `NoShardAnswered` it was a fault — a
    // `500` telling the client not to retry, and an `ERROR` line per search (ROADMAP M6,
    // session 4).
    if let Some(shed) = failures
        .iter()
        .map(|(_, err)| shed_again(err))
        .collect::<Option<Vec<_>>>()
        .and_then(|sheds| sheds.into_iter().next())
    {
        return Some(shed);
    }

    // Damaged on every shard this node has of it, which on a node with one shard is any damage:
    // the damage is the answer, and its `503` says what to do about it.
    if failures.iter().all(|(_, err)| is_damaged_index(err)) {
        return Some(OrchestratorError::Storage(StoreError::DamagedIndex(
            index.to_string(),
        )));
    }

    let mut reasons: Vec<String> = Vec::new();
    for (_, err) in failures {
        let reason = match err {
            OrchestratorError::Io(io) => io.to_string(),
            other => other.to_string(),
        };
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }

    Some(OrchestratorError::NoShardAnswered {
        index: index.to_string(),
        reasons: reasons.join("; "),
        // A shed shard never ran the query, so it says nothing about whose fault it was: the
        // shards that did run it decide. Counting it against the caller would turn a query the
        // caller must fix into a `500` whenever the node was also busy.
        caller_error: failures
            .iter()
            .filter(|(_, err)| shed_again(err).is_none())
            .all(|(_, err)| is_caller_error(err)),
    })
}

/// `err` again when it is shed work — refused before it started because the node was behind —
/// and `None` for anything else. The two kinds `AppError::from_route` answers as a shed.
fn shed_again(err: &OrchestratorError) -> Option<OrchestratorError> {
    match *err {
        OrchestratorError::ReadDeadlineExpired {
            waited_ms,
            budget_ms,
        } => Some(OrchestratorError::ReadDeadlineExpired {
            waited_ms,
            budget_ms,
        }),
        OrchestratorError::Overloaded {
            predicted_wait_ms,
            budget_ms,
        } => Some(OrchestratorError::Overloaded {
            predicted_wait_ms,
            budget_ms,
        }),
        _ => None,
    }
}

/// Whether a shard could not answer because the index's file on it is damaged.
pub(crate) fn is_damaged_index(err: &OrchestratorError) -> bool {
    matches!(err, OrchestratorError::Storage(StoreError::DamagedIndex(_)))
}

/// The per-shard failures as a response reports them, one line each, naming the shard.
pub(super) fn shard_error_notes(failures: &[(Uuid, OrchestratorError)]) -> Vec<String> {
    failures
        .iter()
        .map(|(shard_id, err)| format!("Shard {}: {}", shard_id, err))
        .collect()
}

/// Report the shards that could not be read, and only then.
///
/// Absent means every shard answered, which is what makes its presence worth reading — the same
/// rule the federated search follows for the indexes it could not reach. An `errors: []` on every
/// successful search teaches a caller to skip the key, which is precisely the habit that hides
/// the one response where it matters.
pub(super) fn attach_shard_errors(response: &mut JsonValue, errors: Vec<String>) {
    if errors.is_empty() {
        return;
    }
    if let Some(object) = response.as_object_mut() {
        object.insert(
            "errors".to_string(),
            JsonValue::Array(errors.into_iter().map(JsonValue::String).collect()),
        );
    }
}

/// Response key listing the clauses the query parser dropped.
///
/// Absent on a clean parse rather than present and empty, so a caller can test for presence.
pub(crate) const DISCARDED_CLAUSES_FIELD: &str = "_discarded_clauses";

/// Attach `DISCARDED_CLAUSES_FIELD` to a search response, if anything was discarded.
pub(super) fn attach_discarded(response: &mut JsonValue, discarded: Vec<String>) {
    if discarded.is_empty() {
        return;
    }
    if let Some(obj) = response.as_object_mut() {
        obj.insert(
            DISCARDED_CLAUSES_FIELD.to_string(),
            JsonValue::Array(discarded.into_iter().map(JsonValue::String).collect()),
        );
    }
}

/// Notes for projected fields the index does not have.
///
/// A projection drops an unknown field without complaint, so a keyword lifted out of prose —
/// `find tax return forms` — would otherwise answer with documents carrying no fields. Metadata
/// names and `shard_id` are added by the response itself and so are always projectable.
///
/// A sort is not noted here, because an unknown sort field is refused outright — see
/// [`unsortable_sort_field`]. A dropped projection still leaves an answer worth returning; a
/// dropped sort leaves the hits in an order the caller did not ask for.
///
/// Skipped entirely for an index whose schema is not yet known, where every field would look
/// unknown.
pub(super) fn unknown_projection_fields(
    schema: &IndexSchema,
    fields: Option<&[String]>,
) -> Vec<String> {
    if schema.fields.is_empty() {
        return Vec::new();
    }

    let known = |name: &str| name.starts_with('_') || schema.fields.contains_key(name);
    let note = |clause: &str, field: &str| {
        format!(
            "'{clause} {field}' names a field this index does not have, so the clause had no \
             effect; if it was meant as query text, quote it or drop the keyword"
        )
    };
    // A ghost is a field of the schema, and no hit carries it: its text is its source's.
    let ghost_note = |field: &str| {
        let ghost = schema.fields.get(field)?.ghost.as_ref()?;
        Some(format!(
            "'return {field}' names a ghost field, which is searched but never returned; its \
             value is in '{}'",
            ghost.source
        ))
    };

    fields
        .unwrap_or_default()
        .iter()
        .filter_map(|field| {
            if !known(field) {
                Some(note("return", field))
            } else {
                ghost_note(field)
            }
        })
        .collect()
}

/// The field a note of [`unknown_projection_fields`] is about; `None` for any other note, which is
/// about the query's own text.
pub(crate) fn projected_field(note: &str) -> Option<&str> {
    let (field, _) = note.strip_prefix("'return ")?.split_once("' names a ")?;
    Some(field)
}

/// The projection as the documents can answer it.
///
/// On an index with a shadow field the identifier travels under the shadow name and no hit
/// carries `id`, so a projection naming `id` is rewritten to the name the hits have. Everywhere
/// else the rewrite is identity: `document_key_field` is `id` on a plain index. Done once,
/// before the list is checked or applied, so `return id` on a shadow index finds the field
/// rather than reporting it missing and returning a document with nothing in it.
pub(super) fn normalize_projection_fields(schema: &IndexSchema, fields: &[String]) -> Vec<String> {
    let key = storage::document_key_field(schema);
    if key == "id" {
        return fields.to_vec();
    }
    fields
        .iter()
        .map(|field| {
            if field == "id" {
                key.clone()
            } else {
                field.clone()
            }
        })
        .collect()
}

/// Whether a value written under a name for the document key is that key.
///
/// The identifier itself is always a string — `DocPayload.id`, the redb key — while a body may
/// carry it as a number: a numeric primary key, an id read out of a column that was integral at
/// the source. So the identifier is read as a number too before those two are called a
/// disagreement, which is what keeps a body saying `"id": 42` beside an envelope saying `"42"`
/// from being refused. Any other JSON type is not an identifier and cannot name one.
pub(super) fn names_identifier(value: &JsonValue, id: &str) -> bool {
    match value {
        JsonValue::String(text) => text == id,
        JsonValue::Number(number) => id
            .parse::<serde_json::Number>()
            .is_ok_and(|written_as| &written_as == number),
        _ => false,
    }
}

/// Why a document cannot be stored under the identifier it arrived with, if it cannot.
///
/// The key travels beside the body, not inside it: `DocPayload.id` is the redb key, the term
/// tantivy indexes, and the value `reconstruct_shadow_fields_owned` writes back into every hit
/// on the way out. Keeping it in the stored blob as well would hold a second copy of the same
/// string, which is why the documented bulk shape — `{"id": "...", "doc": {...}}` — leaves it
/// out of `doc`, and why the read path treats the key as authoritative when the blob has no
/// `id` of its own. Validation reads the envelope for that reason: demanding `id` inside the
/// body refused every document written in the shape the API documents.
///
/// A body that does carry `id` is the older shape and still valid, but only while it agrees
/// with the envelope. Disagreement is refused for the same reason a disagreeing shadow field
/// is: the blob keeps its own `id` and reconstruction prefers it, so the document would answer
/// to the key it was stored under and report a different one to whoever found it.
pub(super) fn unusable_document_identity(id: &str, doc: &JsonValue) -> Option<String> {
    let obj = match doc.as_object() {
        Some(obj) => obj,
        None => return Some("Document body must be a JSON object".to_string()),
    };

    if id.is_empty() {
        return Some(
            "Document must be written with a non-empty 'id' beside its body: the identifier is \
             the key it is stored, updated and looked up under. The body itself does not have to \
             repeat it."
                .to_string(),
        );
    }

    let body_id = obj.get("id")?;
    (!names_identifier(body_id, id)).then(|| {
        format!(
            "document is written under id={id} but its body says id={body_id}. The identifier \
             beside the body is the key the document is stored under, so the two cannot differ: \
             a later read would find this document as {id} and report {body_id}. Leave 'id' out \
             of the body — it is supplied from the key — or correct one of the two."
        )
    })
}

/// Why a document's shadow fields cannot be stored as written, if they cannot.
///
/// A shadow field is the document key under the source's own name, and nothing holds a second
/// copy of the value: the write path strips the field out of the stored blob
/// (`filter_unstored_fields_owned`) and the read path writes the key back under it
/// (`reconstruct_shadow_fields_owned`). That round trip returns what was written only while the
/// two agree, so a document saying otherwise has that value silently and unrecoverably
/// discarded — it is refused here rather than accepted and destroyed.
///
/// The rest of the design already rests on this: `document_key_field` picks any one shadow name
/// to read the key back under and reconstruction writes the key under every one, both defensible
/// only if all of them mean the key. The bundled importer checks it before promoting a column to
/// shadow; this is the same rule for a write arriving by any other route.
///
/// Absence is not disagreement. A document may omit a shadow field entirely — the ordinary case
/// for a rewritten document — and reconstruction supplies it on the way out.
///
/// `id` is the identifier the write arrived with rather than anything read out of the body,
/// because a body need not carry `id` at all. Reading it from the body skipped this check
/// entirely on exactly the documents the documented bulk shape sends.
pub(super) fn disagreeing_shadow_field(
    doc: &JsonValue,
    schema: &IndexSchema,
    id: &str,
) -> Option<String> {
    if !schema.has_shadow_fields() {
        return None;
    }
    let obj = doc.as_object()?;

    // Sorted, so a document disagreeing under two names names the same one every time.
    let names = schema.shadow_names();

    names.into_iter().find_map(|name| {
        let value = obj.get(name)?;
        (!names_identifier(value, id)).then(|| {
            format!(
                "field '{name}' is a shadow of 'id' and must carry the same value, but this \
                 document has {name}={value} and id={id}. A shadow field is a name for the \
                 identifier rather than a field of its own, so nothing would store {value} and \
                 a later read would report {id} under '{name}'. Write the value under a \
                 different field name, or correct the identifier."
            )
        })
    })
}

/// Why this document cannot be written, if it names a ghost field.
///
/// Refused rather than dropped: a ghost's column is filled from its source, and the field is
/// never stored, so the value would vanish with nothing said. The first ghost in sorted order is
/// named, so a document naming two names the same one every time.
pub(super) fn written_ghost_field(doc: &JsonValue, schema: &IndexSchema) -> Option<String> {
    if !schema.has_ghost_fields() {
        return None;
    }
    let (name, ghost) = doc
        .as_object()?
        .keys()
        .filter_map(|name| Some((name, schema.fields.get(name)?.ghost.as_ref()?)))
        .min_by_key(|(name, _)| *name)?;
    Some(format!(
        "field '{name}' is a ghost of '{source}': its column is filled from '{source}' and it is \
         never stored, so a value written under it would be neither stored nor indexed. Write the \
         text to '{source}' instead",
        source = ghost.source
    ))
}

/// The field type a value would be given if the schema had never seen the field.
///
/// `FieldDef::infer_type_from_value` is the one reading of this, shared with the storage layer's
/// own evolution and with the sampling that builds an index's first schema. It was two: this had
/// its own copy of the same match, and the two agreed only for as long as nobody edited one of
/// them — which is how a list came to be typed by its elements on a write to an existing field
/// and as text on the write that created the index.
///
/// It is deliberately not applied to `id`: the document key is text whatever it looks like, and
/// inferring `i64` from a numeric identifier is how an index came to declare `id` as a type the
/// key it builds does not use.
pub(super) fn infer_field_type(value: &JsonValue) -> TantivyFieldType {
    FieldDef::infer_type_from_value(value)
}

/// Whether a field declared as one type can hold a single value.
///
/// **A numeric field is asked the writer's own question**, not whether two type names match.
/// `add_json_value_to_doc` stores what `as_u64()`/`as_i64()`/`as_f64()` returns and skips the
/// value when one returns `None`, so that call *is* the definition of what the field can hold.
/// Comparing inferred names instead disagreed with it in both directions, because
/// `infer_type_from_value` reads every integer that fits in an `i64` as `I64`:
///
/// - a declared `u64` refused `2018` and `0` — every ordinary non-negative integer — and
///   accepted only what exceeds `i64::MAX`, while the writer's `as_u64()` would have stored
///   any of them.
/// - a declared `f64` refused `3`, `0` and `-5` — every whole number — and accepted only a
///   value written with a fraction, while `as_f64()` widens an integer to a float happily.
///
/// Both were refusals of documents the engine can hold, which is the mirror of the silent loss
/// this function exists to prevent, and both are gone now that the question is the writer's.
/// The refusals that matter still stand, because `as_*` returns `None` for exactly them: a
/// negative into a `u64`, a fraction into an integer, an integer past `i64::MAX` into an `i64`.
///
/// **A string field is asked the same way**: the writer stores any string, so any string fits,
/// whatever type its spelling would infer. A type is never *changed* to fit a value — widening an already-built column needs a rebuild,
/// which no write path performs (see `IndexSchema::evolve_field`).
///
/// Values whose *shape* rather than type decides the answer — a list, a null, a text or json
/// field that takes anything, a facet path — are settled by `unstorable_value` before this is asked.
pub(super) fn scalar_type_is_storable(declared: &TantivyFieldType, value: &JsonValue) -> bool {
    match declared {
        TantivyFieldType::U64 => return value.as_u64().is_some(),
        TantivyFieldType::I64 => return value.as_i64().is_some(),
        TantivyFieldType::F64 => return value.as_f64().is_some(),
        // The writer stores any string under a string field with `as_str()`. Asking what the
        // string looks like refused a version `284.08.25` or a code `10.0.0.1` there — values
        // that infer as a date or an address — though the field holds them as they are.
        TantivyFieldType::String => return value.is_string(),
        _ => {}
    }

    *declared == infer_field_type(value)
}

/// Why the field cannot hold this value, if it cannot.
///
/// The question is what the write path can store, which is a wider question than whether two
/// type names match — see `storage::add_json_value_to_doc`, which is the other half of this
/// answer and has to agree with it exactly. Where they disagree the cost is silent: a value the
/// validator waves through and the writer skips leaves a document stored with that field
/// unindexed, and a query over the field simply never matches it.
///
/// **A list is several values of the field.** Every tantivy field is multivalued — two `add_i64`
/// calls under one field store two values of it, the fast column reports
/// `Cardinality::Multivalued`, and a range query matches the document if any one value falls
/// inside. So `{"risk_score": [9, 12]}` belongs in an `i64` field, and each element is checked
/// on its own. One level is flattened and no more, which is exactly what the writer does with
/// it: a list or an object *among* those elements is refused, because the writer has no `add_*`
/// call to make for one and would skip it.
///
/// **A text or json field takes anything**, because the writer serializes whatever it is given
/// into text. A list under one of those is indexed as its own JSON text rather than split, so
/// it is not looked into here either. **Bytes** wants a list of byte values and nothing else.
///
/// **Null is the absence of a value**, and any field may be absent. The writer adds nothing, no
/// query matches it, and the document reads back exactly as written — so refusing a document
/// for carrying an explicit null where it could have omitted the key would be a distinction
/// without a difference to anything downstream.
pub(super) fn unstorable_value(
    field: &str,
    declared: &TantivyFieldType,
    value: &JsonValue,
) -> Option<String> {
    if value.is_null() {
        return None;
    }

    match declared {
        // Takes the value whole, whatever shape it has.
        TantivyFieldType::Text | TantivyFieldType::Json => None,
        // Takes a list of byte values, and only that. Not routed through the element-wise
        // branch below, because a list means something different here: `[1, 2]` under an `i64`
        // is two values of the field, while under `bytes` it is one two-byte value. So every
        // element has to fit, and one that does not refuses the value rather than itself.
        TantivyFieldType::Bytes => match value.as_array() {
            Some(items) => items
                .iter()
                .find_map(storage::byte_value_error)
                .map(|why| format!("field '{field}': {why}")),
            None => Some(type_mismatch(field, declared, value)),
        },
        _ => match value.as_array() {
            // Several values of the field, each held to the declared type on its own.
            Some(items) => items
                .iter()
                .find_map(|item| unstorable_scalar(field, declared, item)),
            None => unstorable_scalar(field, declared, value),
        },
    }
}

/// Why the field cannot hold one value of it, if it cannot.
///
/// Split out so that a list and a scalar are judged identically: the writer flattens a list into
/// one `add_*` call per element, so an element the field cannot hold is exactly as unstorable in
/// a list of three as it is on its own.
///
/// A facet is the one type whose *value* rather than type decides the answer — `"/a/b"` and
/// `"a/b"` are both strings and only one is a path — so it is asked of the parser the writer
/// uses, `storage::facet_path_error`, rather than of `infer_field_type`, which reads every
/// facet path as text and would refuse the whole type.
///
/// A list or an object is refused before anything else is asked. `infer_field_type` reads a list
/// by what it holds — `[1, 2]` is `I64` — which is right for typing a field nobody declared and
/// wrong here: it made a *nested* list look like a value a numeric field accepts, where the
/// writer's `as_i64()` returns `None` and skips it, storing the document with the field
/// unindexed. That is the one outcome this function exists to prevent.
pub(super) fn unstorable_scalar(
    field: &str,
    declared: &TantivyFieldType,
    value: &JsonValue,
) -> Option<String> {
    if value.is_null() {
        return None;
    }

    let shape = match value {
        JsonValue::Array(_) => Some("a list"),
        JsonValue::Object(_) => Some("an object"),
        _ => None,
    };
    if let Some(shape) = shape {
        return Some(format!(
            "field '{field}': {shape} is not one value a {declared:?} field can hold. A list \
             under this field is several values of it, flattened one level — so the elements are \
             the values, and a list or an object among them is not one"
        ));
    }

    // Like a facet, decided by the value: every address is a string, and so is everything else.
    // Named, since the type alone — "expected Ip, got Text" — does not say which value of a list
    // or which of a thousand rows it was, and two near misses are common enough to name too.
    if matches!(declared, TantivyFieldType::Ip) {
        let address = value
            .as_str()
            .filter(|s| s.parse::<std::net::IpAddr>().is_ok());
        return address.is_none().then(|| ip_mismatch(field, value));
    }

    if matches!(declared, TantivyFieldType::Facet) {
        return match value.as_str() {
            Some(path) => {
                storage::facet_path_error(path).map(|why| format!("field '{field}': {why}"))
            }
            None => Some(type_mismatch(field, declared, value)),
        };
    }

    // A date is written or counted, and `infer_field_type` only knows the written form: it reads
    // a number as an integer, which the declared type does not match, so every timestamp sent as
    // epoch seconds — the shape most exporters emit — was refused.
    if matches!(declared, TantivyFieldType::Date) {
        return (!storage::is_date_value(value)).then(|| type_mismatch(field, declared, value));
    }

    (!scalar_type_is_storable(declared, value)).then(|| type_mismatch(field, declared, value))
}

/// The wording for a value an ip field cannot hold: the value itself, and why where it is a
/// near miss — a CIDR block, or an address with its port.
pub(super) fn ip_mismatch(field: &str, value: &JsonValue) -> String {
    let mut shown = value.to_string();
    if shown.chars().count() > 80 {
        shown = shown.chars().take(80).collect::<String>() + "…";
    }
    let why = match value.as_str().map(str::trim) {
        Some(text) if looks_like_cidr(text) => {
            " — a CIDR block is a query (`field:10.0.0.0/8`), not a value; write an address"
        }
        Some(text)
            if text.rsplit_once(':').is_some_and(|(host, port)| {
                port.parse::<u16>().is_ok()
                    && host
                        .trim_matches(|c| c == '[' || c == ']')
                        .parse::<std::net::IpAddr>()
                        .is_ok()
            }) =>
        {
            " — write the address without its port"
        }
        Some(text) if text != value.as_str().unwrap_or_default() => {
            " — it has whitespace around it"
        }
        _ => "",
    };
    format!("field '{field}': {shown} is not an IPv4 or IPv6 address, which an ip field holds{why}")
}

fn looks_like_cidr(text: &str) -> bool {
    text.split_once('/').is_some_and(|(address, bits)| {
        bits.parse::<u8>().is_ok() && address.parse::<std::net::IpAddr>().is_ok()
    })
}

/// The one wording for a value whose type the field cannot hold.
pub(super) fn type_mismatch(field: &str, declared: &TantivyFieldType, value: &JsonValue) -> String {
    format!(
        "Type mismatch for field '{field}': expected {declared:?}, got {:?}",
        infer_field_type(value)
    )
}

/// The sort field a search cannot be answered with, if the caller named one.
///
/// Why the engine will refuse to order by this field, if it will.
///
/// A sort fails in every shard at once or in none of them, and scatter-gather reports the first
/// as a partial outage: 200, an empty `hits` array, and the reason buried in per-shard `errors`,
/// which reads as "nothing matched". So a refusal the engine is certain to issue is issued here,
/// before the fan-out, where it can be an error about the request.
///
/// The question asked is the engine's own — "can I order by this column?" — not the narrower
/// "does a column of this name exist". Both refusals reach the caller identically, so checking
/// only for the name lets the other kind through.
///
/// What may be sorted on:
/// - a field with a fast column, which the collector orders by.
/// - a text or string field without one, which is ordered after the fetch. Approximate rather
///   than refused, and [`APPROXIMATE_SORT_FIELD`] says so.
/// - `id`, which every Tantivy schema carries and no `IndexSchema` lists.
/// - a shadow field, which is the caller's name for `id`. The engine sorts by the key's column
///   exactly as it queries by it, so both names order by the same values.
///
/// What may not: a name absent from the schema, `_seq`, or a non-text field without a fast
/// column. `_`-prefixed names are not waved through here the way [`unknown_projection_fields`]
/// waves them through: a projection asking for response metadata is meaningful, a sort on it is
/// not.
///
/// Decided from the declared schema, which is what a router holds without opening an index. That
/// leaves one refusal undecidable here: `fast` is a declaration and the column is written from it
/// at index time, so a numeric field declared `fast` after its index was built has no column to
/// order by and only the built index knows. Every other refusal the engine can reach is reachable
/// from the declaration.
///
/// Skipped entirely for an index whose schema is not known yet, where every field would look
/// unknown.
pub(super) fn unsortable_sort_field(
    schema: &IndexSchema,
    sort: Option<&SortSpec>,
) -> Option<OrchestratorError> {
    let field = &sort?.field;
    if schema.fields.is_empty() {
        return None;
    }

    // The document key, under its own name or under a shadow name that stands for it.
    if field == "id" || schema.is_shadow_field(field) {
        return None;
    }

    let refuse = |reason: String| {
        Some(OrchestratorError::UnsortableField {
            field: field.clone(),
            reason,
        })
    };

    // Retired, and so present only in the schema record of an index built before it was retired
    // — which is why its absence from the record cannot be what refuses it. Every field listing
    // hides it, and the engine refuses it in each shard.
    if field == "_seq" {
        return refuse("the field is internal and no index reports it".to_string());
    }

    // A path inside a json field (ROADMAP P7), sorted on the path's columns. Whether any document
    // holds a value there only the shards know; one that holds none sorts every hit as missing.
    if let Some((root, def, _)) = schema.json_path_root(field) {
        if !def.indexes_paths() {
            return refuse(format!(
                "'{root}' is a json field indexed as the words of its value, not by path \
                 (`paths: false`), so nothing inside it has a value to sort by; declare it with \
                 `paths: true` and load it again"
            ));
        }
        if !def.is_fast() {
            return refuse(format!(
                "'{root}' is declared `fast: false`, so its paths have no column to sort on; \
                 declare it `fast: true` and load it again"
            ));
        }
        return None;
    }

    let Some(def) = schema.fields.get(field) else {
        return refuse("the index has no column of that name".to_string());
    };

    // A text sort orders the candidates by the stored value, and a ghost has none: every row
    // would sort as missing.
    if let Some(ghost) = &def.ghost {
        return refuse(format!(
            "a ghost field holds no value of its own to sort by; sort on '{}', its source",
            ghost.source
        ));
    }

    // A json field's columns are one per path; the whole value has nothing to order by.
    if def.field_type == TantivyFieldType::Json {
        return refuse(if def.indexes_paths() {
            format!(
                "a json field has no single value to sort by; sort on a path inside it, \
                 '{field}.<path>'"
            )
        } else {
            "a json field has no single value to sort by; sort on another field".to_string()
        });
    }

    if def.is_fast()
        || matches!(
            def.field_type,
            TantivyFieldType::Text | TantivyFieldType::String
        )
    {
        return None;
    }

    // Two different refusals, because a caller can act on one of them and not the other. A
    // numeric or date field is one schema edit and a rebuild away from sorting; a boolean, bytes,
    // ip, json or facet field is never getting a column, since the index builder adds those types
    // without reading `fast` at all. Telling the second kind to "declare it fast" sends the caller
    // to make an edit that changes nothing — and one that used to *look* like it worked, because
    // the declaration was reported back as `true` while the guard waved the sort through to fail
    // in every shard.
    if !FieldDef::can_be_fast(&def.field_type) {
        return refuse(format!(
            "a {} field has no column to sort on, and declaring it fast cannot give it one",
            def.field_type.as_str()
        ));
    }

    refuse(format!(
        "a {} field must be declared fast to sort, and this one is not",
        def.field_type.as_str()
    ))
}

/// Refuse a min or max the engine cannot answer, before any shard is asked (ROADMAP K1).
///
/// A metric is answerable exactly when the field is an `i64`, `u64`, `f64` or `date` with a fast
/// column — `sortable` and numeric or a date, as `describe_index` reports it. Unlike a sort, a
/// text or string field is refused rather than approximated: its fast column answers a metric
/// with a null that reads as "no data", and a min over words is not what anyone asked. `id` and
/// its shadow names are strings, and so refused too.
///
/// Decided from the declared schema, as [`unsortable_sort_field`] is, with the same blind spot: a
/// field declared fast after its index was built has no column, and each shard refuses it.
/// Skipped for an index whose schema is not known yet.
pub(super) fn unmeasurable_metric_field(
    schema: &IndexSchema,
    metrics: Option<&storage::MetricsSpec>,
) -> Option<OrchestratorError> {
    let metrics = metrics?;
    if schema.fields.is_empty() {
        return None;
    }
    for field in metrics.fields() {
        let refuse = |reason: String| {
            Some(OrchestratorError::UnmeasurableField {
                field: field.to_string(),
                reason,
            })
        };
        if field == "id" || schema.is_shadow_field(field) {
            return refuse("it is the document key, a string, which has no min or max".into());
        }
        let Some(def) = schema.fields.get(field) else {
            return refuse("the index has no column of that name".into());
        };
        if let Some(ghost) = &def.ghost {
            return refuse(format!(
                "a ghost field holds no value of its own; measure '{}', its source",
                ghost.source
            ));
        }
        if !matches!(
            def.field_type,
            TantivyFieldType::I64
                | TantivyFieldType::U64
                | TantivyFieldType::F64
                | TantivyFieldType::Date
        ) {
            return refuse(format!(
                "a {} field has no min or max; they apply to i64, u64, f64 and date fields",
                def.field_type.as_str()
            ));
        }
        if !def.is_fast() {
            return refuse(format!(
                "a {} field must be declared fast for a min or max, and this one is not",
                def.field_type.as_str()
            ));
        }
    }
    uncountable_value_field(schema, metrics)
}

/// The refusal for a `values` count on a field the engine has nothing to count from (ROADMAP
/// A10), or for a `top` out of bounds. A string or boolean field counts from its postings, a
/// text field whose tokenizer keeps the whole value too (`raw`, `raw_fold`), which is how a ghost
/// is declared — `dirname(path)` counted is a count by directory; a number or a date needs its
/// fast column. A text field that splits words holds words, not values, and is refused rather
/// than answered with counts of words. Decided from the declared schema, as [`unmeasurable_metric_field`] is.
fn uncountable_value_field(
    schema: &IndexSchema,
    metrics: &storage::MetricsSpec,
) -> Option<OrchestratorError> {
    if let Some(reason) = metrics.top_refusal() {
        return Some(OrchestratorError::Validation(reason));
    }
    if schema.fields.is_empty() {
        return None;
    }
    for field in metrics.value_fields() {
        let refuse = |reason: String| {
            Some(OrchestratorError::UncountableField {
                field: field.to_string(),
                reason,
            })
        };
        if field == "id" || schema.is_shadow_field(field) {
            return refuse("it is the document key, one document per value".into());
        }
        let Some(def) = schema.fields.get(field) else {
            return refuse("the index has no column of that name".into());
        };
        match def.field_type {
            TantivyFieldType::String | TantivyFieldType::Boolean => {
                if !def.indexed && !def.is_fast() {
                    return refuse(
                        "it is neither indexed nor fast, so nothing records its values".into(),
                    );
                }
            }
            TantivyFieldType::I64
            | TantivyFieldType::U64
            | TantivyFieldType::F64
            | TantivyFieldType::Date => {
                if !def.is_fast() {
                    return refuse(format!(
                        "a {} field must be declared fast for its values to be counted, and this \
                         one is not",
                        def.field_type.as_str()
                    ));
                }
            }
            // A text field whose tokenizer keeps the whole value holds values, as a string field
            // does: a ghost is declared that way.
            TantivyFieldType::Text
                if matches!(def.tokenizer.as_deref(), Some("raw" | "raw_fold")) =>
            {
                if !def.indexed {
                    return refuse("it is not indexed, so nothing records its values".into());
                }
            }
            TantivyFieldType::Text => {
                return refuse(
                    "a text field that splits words holds words, not values; count a string field, or a \
                     ghost of this one with the raw tokenizer"
                        .into(),
                );
            }
            _ => {
                return refuse(format!(
                    "a {} field has no values to count; values apply to string, boolean, i64, \
                     u64, f64 and date fields",
                    def.field_type.as_str()
                ));
            }
        }
    }
    None
}

/// Collect the distinct dropped clauses from per-node responses.
///
/// Cross-node merges see [`DISCARDED_CLAUSES_FIELD`] as JSON rather than as a typed reply.
pub(super) fn collect_discarded(responses: &[JsonValue]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for response in responses {
        let Some(notes) = response
            .get(DISCARDED_CLAUSES_FIELD)
            .and_then(|value| value.as_array())
        else {
            continue;
        };
        for note in notes.iter().filter_map(|note| note.as_str()) {
            if !out.iter().any(|existing| existing == note) {
                out.push(note.to_string());
            }
        }
    }
    out
}

/// Response key naming the field whose sort order is an approximation.
///
/// Absent when the order is exact, which is the common case — present means the hits are in the
/// alphabetical order of a *sample* of the matches rather than of all of them. See
/// [`storage::SearchOutcome::approximate_sort`].
///
/// Carries the field name rather than `true`, because the caller's next move is to look that
/// field up in the schema and see that it has no fast column.
pub(crate) const APPROXIMATE_SORT_FIELD: &str = "_approximate_sort";

/// Attach [`APPROXIMATE_SORT_FIELD`] to a search response, if the order returned is approximate.
pub(super) fn attach_approximate_sort(response: &mut JsonValue, field: Option<String>) {
    let Some(field) = field else {
        return;
    };
    if let Some(obj) = response.as_object_mut() {
        obj.insert(APPROXIMATE_SORT_FIELD.to_string(), JsonValue::String(field));
    }
}

/// The approximated field from per-node responses, if any node reported one.
///
/// One field, not a list: every node ran the same sort on the same field, so either that field
/// has a fast column everywhere or it has one nowhere. A node whose shards are all empty reports
/// nothing at all, which is why the first answer wins rather than requiring agreement.
pub(super) fn collect_approximate_sort(responses: &[JsonValue]) -> Option<String> {
    responses.iter().find_map(|response| {
        response
            .get(APPROXIMATE_SORT_FIELD)
            .and_then(|value| value.as_str())
            .map(str::to_string)
    })
}

/// The response key saying an unqualified term searched fewer default fields than the index has,
/// because the node's `max_default_fields` capped them. See
/// [`storage::SearchOutcome::narrowed_default_fields`].
///
/// Carries the fields searched rather than `true`, because the caller's next move is to see
/// whether the field it cares about is among them, and to name it if it is not.
pub(crate) const NARROWED_DEFAULT_FIELDS: &str = "_narrowed_default_fields";

/// Attach [`NARROWED_DEFAULT_FIELDS`] to a search response, if the default fields were narrowed.
pub(super) fn attach_narrowed_default_fields(
    response: &mut JsonValue,
    narrowed: Option<storage::NarrowedDefaultFields>,
) {
    let Some(narrowed) = narrowed else {
        return;
    };
    if let (Some(obj), Ok(value)) = (response.as_object_mut(), serde_json::to_value(narrowed)) {
        obj.insert(NARROWED_DEFAULT_FIELDS.to_string(), value);
    }
}

/// The narrowing from per-node responses, if any node reported one. First-wins, for the reason
/// [`collect_approximate_sort`] gives: the nodes ran one query against one index.
pub(super) fn collect_narrowed_default_fields(
    responses: &[JsonValue],
) -> Option<storage::NarrowedDefaultFields> {
    responses.iter().find_map(|response| {
        response
            .get(NARROWED_DEFAULT_FIELDS)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    })
}

/// Cap the arrays of every hit in a search response, in place. See
/// [`storage::cap_document_arrays`].
///
/// The shards already cap what they build, so on a cluster of one build this changes nothing —
/// the cap is idempotent and keeps the account the shard wrote. It is here for a peer on a
/// build that predates the cap: it decodes the op's `array_limit` as absent and sends whole
/// arrays, and the node that answers the caller is the one that owes the caller the bound.
pub(super) fn cap_hit_arrays(response: &mut JsonValue, max: usize) {
    if let Some(hits) = response.get_mut("hits").and_then(|h| h.as_array_mut()) {
        for hit in hits.iter_mut() {
            storage::cap_document_arrays(hit, max);
        }
    }
}

/// The ordering between two sort values, whatever document or key carried them.
///
/// Integer values are compared as `i64` first (so keys beyond f64's exact-integer
/// range, e.g. large ids or nanosecond timestamps, order precisely); otherwise values
/// are compared as `f64`, then fall back to string comparison. A missing value sorts
/// last, regardless of the requested order — a reversal orders what is there, it does
/// not promote what is not.
///
/// Factored out of [`compare_hits_by_field`] because two things order hits this way:
/// stamped `SORT_KEY_FIELD` values on documents (the cross-node merge), and the
/// [`storage::SortKey`] a key-phase hit carries (the shard merge). One comparator keeps
/// the two orders identical.
///
/// Values of different kinds order by kind — numbers, then dates at a json path, then text,
/// then booleans — whichever way the sort goes, which is the order a shard sorts a json path
/// holding several kinds in (ROADMAP P7). A field of any other type gives keys of one kind.
pub(super) fn compare_sort_values(
    a: Option<&JsonValue>,
    b: Option<&JsonValue>,
    order: SortOrder,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    match (a, b) {
        (Some(x), Some(y)) => {
            let kinds = SortKind::of(x).cmp(&SortKind::of(y));
            if kinds != Ordering::Equal {
                return kinds;
            }
            let base = match (x.as_i64(), y.as_i64()) {
                (Some(nx), Some(ny)) => nx.cmp(&ny),
                _ => match (x.as_f64(), y.as_f64()) {
                    (Some(nx), Some(ny)) => nx.partial_cmp(&ny).unwrap_or(Ordering::Equal),
                    _ => match (x, y) {
                        (JsonValue::String(sx), JsonValue::String(sy)) => sx.cmp(sy),
                        (JsonValue::Bool(bx), JsonValue::Bool(by)) => bx.cmp(by),
                        _ => json_date(x).cmp(&json_date(y)),
                    },
                },
            };
            match order {
                SortOrder::Asc => base,
                SortOrder::Desc => base.reverse(),
            }
        }
        // Present values sort before missing ones, independent of order.
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// The kind of a sort key, in the order [`compare_sort_values`] places the kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SortKind {
    Number,
    /// A date at a json path, which [`storage::SortKey::JsonDate`] writes as `{"date": seconds}`.
    /// A date field's key is a number: a date field holds nothing else.
    Date,
    Text,
    Boolean,
    Other,
}

impl SortKind {
    pub(crate) fn of(value: &JsonValue) -> SortKind {
        match value {
            JsonValue::Number(_) => SortKind::Number,
            JsonValue::Object(_) if json_date(value).is_some() => SortKind::Date,
            JsonValue::String(_) => SortKind::Text,
            JsonValue::Bool(_) => SortKind::Boolean,
            _ => SortKind::Other,
        }
    }

    fn name(self) -> &'static str {
        match self {
            SortKind::Number => "number",
            SortKind::Date => "date",
            SortKind::Text => "text",
            SortKind::Boolean => "boolean",
            SortKind::Other => "other",
        }
    }
}

/// The seconds of a json-path date key, `{"date": seconds}`.
fn json_date(value: &JsonValue) -> Option<i64> {
    value.get("date")?.as_i64()
}

/// Response key naming the kinds of value a page's sort ordered on, when there were several:
/// `["number", "text"]`. Only a json path can hold more than one kind, and a sort across indexes
/// can meet a field typed differently in each; the hits are in the order
/// [`compare_sort_values`] gives, which the caller needs in order to read them.
pub(crate) const SORT_KINDS_FIELD: &str = "_sort_kinds";

/// Remove the internal `SORT_KEY_FIELD` from every hit in a search response, in place, and say
/// so under [`SORT_KINDS_FIELD`] when the keys were of more than one kind.
///
/// Called once at each client boundary so the key never leaks to callers. The kinds are the
/// page's own: a page holding only the numbers of a path that also holds text says nothing,
/// and the page where the text begins says so.
pub(crate) fn strip_sort_keys(response: &mut JsonValue) {
    let mut kinds: Vec<SortKind> = Vec::new();
    if let Some(hits) = response.get_mut("hits").and_then(|h| h.as_array_mut()) {
        for hit in hits.iter_mut() {
            if let Some(o) = hit.as_object_mut()
                && let Some(key) = o.remove(SORT_KEY_FIELD)
            {
                let kind = SortKind::of(&key);
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
        }
    }
    if kinds.len() > 1
        && let Some(obj) = response.as_object_mut()
    {
        kinds.sort();
        obj.insert(
            SORT_KINDS_FIELD.to_string(),
            JsonValue::from(kinds.iter().map(|kind| kind.name()).collect::<Vec<_>>()),
        );
    }
}

/// Compare two hit documents by a named field for field-sorted search merges.
///
/// Documents missing the field always sort last, regardless of the requested order —
/// see [`compare_sort_values`], which does the comparing.
pub(super) fn compare_hits_by_field(
    a: &JsonValue,
    b: &JsonValue,
    field: &str,
    order: SortOrder,
) -> std::cmp::Ordering {
    compare_sort_values(a.get(field), b.get(field), order)
}

/// Compare two hits by what the caller asked to order on.
///
/// Relevance score descending by default — the engine's own ranking, and the order in which it
/// hands hits back — or the injected `SORT_KEY_FIELD` when a sort was requested. Keyed on that
/// metadata field rather than on the sort field itself, because projection may have removed
/// the latter from the hit.
pub(super) fn compare_hits_primary(
    a: &JsonValue,
    b: &JsonValue,
    sort: Option<&SortSpec>,
) -> std::cmp::Ordering {
    match sort {
        Some(spec) => compare_hits_by_field(a, b, SORT_KEY_FIELD, spec.order),
        None => hit_score(b)
            .partial_cmp(&hit_score(a))
            .unwrap_or(std::cmp::Ordering::Equal),
    }
}

/// How a hit's arrays are cut: at most `limit` elements each — `None` keeps them whole — led by
/// the elements the query matched when `lead_with_matches` is set (ROADMAP P6).
///
/// One value from the op to the shard's fetch, where the whole document still is: the cap and
/// what leads the cut are one decision, made once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ArrayCut {
    pub(crate) limit: Option<usize>,
    pub(crate) lead_with_matches: bool,
}

/// The slice of an ordered result a caller asked for.
///
/// Kept as one value rather than two loose numbers because the two are not independent, and the
/// relationship between them is the whole of paging: see [`SearchWindow::fetch_count`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SearchWindow {
    /// How many ordered hits to discard before the first one returned.
    pub(crate) offset: usize,
    /// How many to return after that.
    pub(crate) limit: usize,
}

impl SearchWindow {
    /// The first `limit` hits — what every caller that does not page asks for.
    pub(super) fn first(limit: usize) -> Self {
        SearchWindow { offset: 0, limit }
    }

    /// Resolve a request's `limit` and `offset` into a window, or say why it cannot be served.
    ///
    /// The rule itself — an absent `limit` is the default rather than zero, and the ceiling
    /// applies to `offset + limit` — is [`cameodb_mcp::checked_search_window`], spelled next to
    /// the bounds the tool schemas advertise, so the schema-side check and this one cannot
    /// drift apart. Every request surface still goes through here, so that all of them apply
    /// the node's default and its ceiling the same way.
    pub(crate) fn checked(
        limit: Option<usize>,
        offset: Option<usize>,
        default_limit: usize,
        max_search_limit: usize,
    ) -> Result<Self, String> {
        let (offset, limit) =
            cameodb_mcp::checked_search_window(limit, offset, default_limit, max_search_limit)?;
        Ok(SearchWindow { offset, limit })
    }

    /// How many hits each source must return for this window to be servable from them.
    ///
    /// `offset + limit`, not `limit`. The skip happens once, after every source's hits have been
    /// merged into one order, so a source that returned only `limit` would leave the window short
    /// as soon as `offset` was non-zero.
    ///
    /// The tempting alternative — telling each source to skip `offset` itself — is wrong rather
    /// than merely different. Every hit in the window may come from a single source, so a source
    /// that skipped `offset` of *its own* hits would drop rows that belong in the answer and
    /// promote rows that do not. This is why Tantivy's own `and_offset` is not used here: it is
    /// the right tool for one segment and the wrong one for a scatter-gather.
    pub(crate) fn fetch_count(&self) -> usize {
        self.offset.saturating_add(self.limit)
    }

    /// Take this window out of a sequence that is already in its final order.
    pub(super) fn apply<T>(&self, ordered: Vec<T>) -> Vec<T> {
        ordered
            .into_iter()
            .skip(self.offset)
            .take(self.limit)
            .collect()
    }
}

/// Order hits gathered from several sources and return the requested window of them.
///
/// `blocks` arrive in the order the sources were **dispatched**, never the order they answered,
/// and that is what makes this deterministic. Neither key a caller can order on is a total
/// order: every document matching one term scores identically, and a sort field repeats as
/// readily as any other value. Where a tie is settled by whichever source replied first, two
/// runs of one query return different documents — measured, not theorised — and a page of such
/// results is a page of nothing.
///
/// So a tie falls back to the source's rank, then to the hit's place within that source's own
/// ordering. Both are fixed before any result arrives, and each source has already ordered its
/// own hits totally — a shard through Tantivy, which breaks its own ties on document address;
/// a node through this same function. The composition is therefore one order, identical on
/// every run.
///
/// Every hit is held before sorting rather than kept in a running top-K. The bound is the same
/// either way, `window.fetch_count()` per source, and a running top-K cannot be made to agree
/// with this: it must decide what to discard while later sources are still unheard, so its answer
/// depends on the order they answer in — exactly what this function exists to remove.
///
/// The window is taken *after* the merge, which is what makes page *k* mean the same thing here
/// as it would on a single source — see [`SearchWindow::fetch_count`].
pub(crate) fn order_hit_blocks(
    blocks: Vec<Vec<JsonValue>>,
    sort: Option<&SortSpec>,
    window: SearchWindow,
) -> Vec<JsonValue> {
    let mut ranked: Vec<(usize, usize, JsonValue)> = blocks
        .into_iter()
        .enumerate()
        .flat_map(|(rank, hits)| {
            hits.into_iter()
                .enumerate()
                .map(move |(position, hit)| (rank, position, hit))
        })
        .collect();

    ranked.sort_by(
        |(left_rank, left_position, left), (right_rank, right_position, right)| {
            compare_hits_primary(left, right, sort)
                .then_with(|| left_rank.cmp(right_rank))
                .then_with(|| left_position.cmp(right_position))
        },
    );

    window
        .apply(ranked)
        .into_iter()
        .map(|(_, _, hit)| hit)
        .collect()
}

/// The page a fan-out has to compose, read off the operation that asked for it.
///
/// One function because there are two fan-outs — [`RouterActor::handle_broadcast`] and
/// [`RouterActor::handle_broadcast_streaming`] — and they answered this differently. Both had
/// their own `match &op`, and the streaming one discarded the offset outright, so a paged search
/// got page 1 whenever `enable_streaming_search` was on (ROADMAP OB8). They also disagreed about
/// `Stream`: one read its limit, the other fell through to the node default and ignored it.
///
/// A `Stream` has no offset to read. It hands the caller the whole result as it is produced, so
/// there is no page to take, and the HTTP stream route refuses an `offset` rather than accepting
/// one it would not honour. Its limit is still its own.
/// No schema, or only the record of a drop: the index does not exist on this node.
pub(super) fn holds_no_index(schema: &IndexSchema) -> bool {
    schema.fields.is_empty() || schema.state == storage::SchemaState::Dropped
}

/// A source of a broadcast search that holds no such index. Not a failure of the search: a
/// node that has not yet heard of a new index answers this too. The search is a `404` only
/// when every source says so.
pub(super) fn holds_no_such_index(err: &OrchestratorError) -> bool {
    matches!(err.verdict(), RemoteVerdict::NotFound)
}

pub(super) fn search_window_for(op: &ClientOp, default_limit: usize) -> SearchWindow {
    match op {
        ClientOp::Search { limit, offset, .. } => SearchWindow {
            offset: offset.unwrap_or(0),
            limit: limit.unwrap_or(default_limit),
        },
        // Nothing else is paged. The value is unused on those paths rather than wrong on them.
        _ => SearchWindow::first(default_limit),
    }
}

/// Nothing about the checks needed to be split. The two hot paths differ in *where* the
/// work runs — inline, or fanned out over rayon — which is `parallel_validate_schema`'s
/// decision to make, and the per-document work is a handful of hash lookups either way.
///
/// `id` is the identifier the write arrived with, beside the body rather than in it — see
/// `unusable_document_identity` for why that is the authoritative one.
pub(super) fn validate_document(
    id: &str,
    doc: &JsonValue,
    schema_cache: &IndexSchema,
) -> SchemaValidationResult {
    // Check 1: the document has a usable identifier, and does not contradict it.
    if let Some(err) = unusable_document_identity(id, doc) {
        return SchemaValidationResult {
            needs_evolution: false,
            new_fields: Vec::new(),
            validation_error: Some(err),
        };
    }

    // Check 2: A shadow field is a name for the identifier, so it has to carry it.
    if let Some(err) = disagreeing_shadow_field(doc, schema_cache, id) {
        return SchemaValidationResult {
            needs_evolution: false,
            new_fields: Vec::new(),
            validation_error: Some(err),
        };
    }

    // Check 3: a ghost is filled from its source and never stored, so a value written under its
    // name would be neither stored nor indexed.
    if let Some(err) = written_ghost_field(doc, schema_cache) {
        return SchemaValidationResult {
            needs_evolution: false,
            new_fields: Vec::new(),
            validation_error: Some(err),
        };
    }

    // Check 4: every field either fits what the schema declares, or is one the schema has
    // yet to hear about.
    let mut needs_evolution = false;
    let mut new_fields = Vec::new();

    if let Some(obj) = doc.as_object() {
        for (key, value) in obj {
            // The key is text whatever it looks like, and the index builds it itself.
            if key == "id" {
                continue;
            }

            match schema_cache.fields.get(key) {
                // A field a write added, still without a column: its type is what its values
                // have been, so one that does not fit widens it rather than being refused.
                Some(existing_field) if existing_field.learned && !existing_field.indexed => {
                    if unstorable_value(key, &existing_field.field_type, value).is_some() {
                        let mut widened =
                            existing_field.field_type.widened(&infer_field_type(value));
                        if unstorable_value(key, &widened, value).is_some() {
                            widened = TantivyFieldType::Text;
                        }
                        needs_evolution = true;
                        new_fields.push((key.clone(), widened));
                    }
                }
                Some(existing_field) => {
                    if let Some(why) = unstorable_value(key, &existing_field.field_type, value) {
                        return SchemaValidationResult {
                            needs_evolution: false,
                            new_fields: Vec::new(),
                            validation_error: Some(why),
                        };
                    }
                }
                None => {
                    // A field the schema has never seen is typed by the value as a whole,
                    // so a list makes a text field rather than a field of its element type:
                    // the next document may carry a list of something else, and text is the
                    // only type that can hold both.
                    needs_evolution = true;
                    new_fields.push((key.clone(), infer_field_type(value)));
                }
            }
        }
    }

    SchemaValidationResult {
        needs_evolution,
        new_fields,
        validation_error: None,
    }
}

/// `stats.schema` on a search answer: the version and thumbprint it was searched under, spelled
/// as `GET /_config` spells them.
pub(super) fn searched_schema_stats(schema: &IndexSchema) -> JsonValue {
    serde_json::json!({
        "version": schema.version,
        "thumbprint": format!("{:016x}", schema.calculate_fingerprint()),
    })
}

/// Where a merged search answer says its nodes searched different schemas.
pub(crate) const SCHEMA_DIVERGENCE_FIELD: &str = "schema_divergence";

/// The schema a node's search answer says it searched under, read from its `stats.schema`.
pub(super) fn searched_schema(value: &JsonValue) -> Option<(u64, String)> {
    let schema = value.get("stats")?.get("schema")?;
    Some((
        schema.get("version")?.as_u64()?,
        schema.get("thumbprint")?.as_str()?.to_string(),
    ))
}

/// Say on a merged search answer which schema its nodes searched under: `stats.schema` when they
/// agree, and [`SCHEMA_DIVERGENCE_FIELD`] listing each one when they do not. Whether they did not.
///
/// Nodes can disagree for a moment — a schema change reaches each node in turn, and a field one
/// node learned from a write is agreed in the background — and an answer merged across that
/// moment can match on one node what another does not. Said here, it can be retried.
pub(super) fn attach_searched_schema(
    response: &mut JsonValue,
    seen: &std::collections::BTreeSet<(u64, String)>,
) -> bool {
    let Some(object) = response.as_object_mut() else {
        return false;
    };
    match seen.len() {
        0 => false,
        1 => {
            let (version, thumbprint) = seen.iter().next().expect("one");
            if let Some(stats) = object.get_mut("stats").and_then(JsonValue::as_object_mut) {
                stats.insert(
                    "schema".to_string(),
                    serde_json::json!({"version": version, "thumbprint": thumbprint}),
                );
            }
            false
        }
        _ => {
            let schemas: Vec<JsonValue> = seen
                .iter()
                .map(|(version, thumbprint)| {
                    serde_json::json!({"version": version, "thumbprint": thumbprint})
                })
                .collect();
            object.insert(
                SCHEMA_DIVERGENCE_FIELD.to_string(),
                serde_json::json!({
                    "schemas": schemas,
                    "note": "the nodes answering this search held different schemas for the \
                             index, so a field may have matched on some and not on others; the \
                             cluster is reconciling them, and the same search shortly after \
                             answers from one schema",
                }),
            );
            true
        }
    }
}
